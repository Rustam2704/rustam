//! Getting a release onto the disk: download its archive, check size and hash, unpack it by our own rules, open it as a
//! package, add it to the install and see that it starts. Nothing is switched here: `fetch` ends with a build in
//! `versions/<id>/` that nothing points to yet.
//!
//! The archive is data from the network. Its hash is checked against the signed manifest before one byte of it is read,
//! and even then it is unpacked entry by entry by this code: only files and directories, only the paths a package may
//! have, nothing twice, never more than the manifest says, and the modes come from the package rule, not from the
//! archive.
//!
//! One update runs at a time: whoever fetches holds the [`UpdateLock`] of the cache folder for the whole run. The
//! archive is one open file with one name per release (version and the start of its checksum): it is written, read
//! back through the same descriptor for its size and hash, and unpacked from that same descriptor. Its path is opened
//! once, and only what is ours (a private regular file) is taken; anything else in its place is removed first.
//!
//! A download that was cut (the window closed, Ctrl+C) leaves its part in the cache: the next fetch of the same
//! release asks the server for the rest with a `Range` request and checks the whole file as always. Every other
//! failure, and success, removes the part; parts of other releases are removed by the next fetch.

use crate::app::App;
use crate::feed::{Release, Transport, Trouble};
use crate::layout::{self, Dirs, Hold, Lock, MANIFEST, Package};
use flate2::read::GzDecoder;
use ring::digest;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::OFlags;
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use rustix::time::Timespec;
use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tar::EntryType;

/// Free space that is left over after the download and the unpacking.
const MARGIN: u64 = 16 << 20;
/// `Downloading` is told at most once per this many bytes.
const REPORT_EVERY: u64 = 64 * 1024;
/// A package has a handful of files; an archive with more entries than this is not one.
const MAX_ENTRIES: usize = 4096;
/// The longest text of a failed start that is kept.
const TEXT_LIMIT: usize = 300;
/// The longest path of an entry: what a file system takes as a name.
const MAX_PATH: usize = 255;
/// Characters of a name that an error text carries.
const NAME_SHOWN: usize = 120;
/// Room the unpacked stream has above `unpacked`: the headers and the padding of the entries.
const STREAM_SLACK: u64 = 1 << 20;
/// The new build's `answers --version` must be through within this.
const START_BOUND: Duration = Duration::from_secs(10);
/// The whole download may take this much plus the time `size` needs at [`SLOWEST`].
const DOWNLOAD_BASE: Duration = Duration::from_secs(120);
/// Bytes per second: a line slower than this does not finish an archive in time (32 kbit/s; a 14 MiB archive may
/// take an hour). The ceiling is there so that a peer who drips bytes cannot hold a download for days; it must not
/// cut a slow but honest line — at 20 KiB/s a 100 kbit/s line was cut at two thirds every time (second security
/// critic, 30.11). The rule between two bytes (30 s) stays the transport's.
const SLOWEST: u64 = 4 * 1024;

/// Where `fetch` is, for a progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Downloading { done: u64, total: u64 },
    Checking,
    Unpacking,
    Adding,
}

/// Why a fetch stopped. Nothing is left installed by a failed fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    NoSpace { need: u64, have: u64, at: PathBuf },
    /// Another update holds the update lock.
    Busy,
    Transport(Trouble),
    WrongSize { expected: u64, got: u64 },
    WrongHash,
    BadArchive(String),
    BadPackage(String),
    /// The package is not the release the manifest named.
    WrongBuild(String),
    /// Its `answers --version` failed: the text it printed.
    DoesNotRun(String),
    Io(String),
}

fn mib(bytes: u64) -> u64 { bytes.div_ceil(1 << 20) }

impl FetchError {
    /// One sentence for the user.
    pub fn text(&self) -> String {
        match self {
            FetchError::NoSpace { need, have, at } => {
                format!("Not enough free space in {}: {} MiB needed, {} MiB free", at.display(), mib(*need), have >> 20)
            }
            FetchError::Busy => "Another update is running".to_string(),
            FetchError::Transport(Trouble::TooBig) => "The download is larger than the update list says".to_string(),
            FetchError::Transport(Trouble::Refused(status)) => format!("The download was refused ({status})"),
            FetchError::Transport(Trouble::Other(why)) => format!("The download failed ({why})"),
            FetchError::Transport(Trouble::Slow) => "The download was too slow to finish in its time; nothing was installed".to_string(),
            FetchError::Transport(trouble) => trouble.text(),
            FetchError::WrongSize { expected, got } => {
                format!("The download is {got} bytes, the update list says {expected}")
            }
            FetchError::WrongHash => "The download does not match its checksum in the update list".to_string(),
            FetchError::BadArchive(why) => format!("The download is not a usable archive ({why})"),
            FetchError::BadPackage(why) => format!("The download is not a complete build ({why})"),
            FetchError::WrongBuild(why) => format!("The download is not the release the update list names ({why})"),
            FetchError::DoesNotRun(why) => format!("The new build does not start ({why})"),
            FetchError::Io(why) => format!("The update could not be saved ({why})"),
        }
    }
}

fn io_error(doing: &str, path: &Path, error: impl std::fmt::Display) -> FetchError {
    FetchError::Io(format!("{doing} {}: {error}", path.display()))
}

/// At most [`NAME_SHOWN`] characters of a name that came from an archive.
fn shown(name: &str) -> String {
    let mut text: String = name.chars().take(NAME_SHOWN).collect();
    if text.len() < name.len() { text.push('…') }
    text
}

// ---- where the download lives, and the one update at a time ----

/// The folder of the download: `$XDG_CACHE_HOME/<app.name>/update` when that is an absolute path, else
/// `$HOME/.cache/<app.name>/update` with an absolute `HOME`. There is no other place: an error, not a temp folder.
pub fn cache_dir(app: &App, lookup: &dyn Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    let absolute = |name: &str| lookup(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let base = match absolute("XDG_CACHE_HOME") {
        Some(cache) => cache,
        None => absolute("HOME").map(|home| home.join(".cache")).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "neither XDG_CACHE_HOME nor HOME names an absolute folder")
        })?,
    };
    Ok(base.join(app.name).join("update"))
}

/// The claim on the download folder: held for the whole of one update, by whoever runs it (the window or the command
/// line), and let go by saying so, as [`Lock`] is. Taking it also clears what an earlier, killed update left behind.
#[derive(Debug)]
pub struct UpdateLock {
    file: File,
    cache: PathBuf,
}

impl Drop for UpdateLock {
    fn drop(&mut self) { let _ = self.file.unlock(); }
}

impl UpdateLock {
    /// Makes the folder (0700) and the lock file (0600) when missing. `None` when another update holds the lock.
    pub fn try_take(cache: &Path) -> io::Result<Option<UpdateLock>> {
        let wrap = |doing: &str, path: &Path, e: io::Error| io::Error::new(e.kind(), format!("{doing} {}: {e}", path.display()));
        fs::DirBuilder::new().recursive(true).mode(0o700).create(cache).map_err(|e| wrap("creating", cache, e))?;
        let path = cache.join("lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&path)
            .map_err(|e| wrap("opening the update lock", &path, e))?;
        match file.try_lock() {
            Ok(()) => {
                let lock = UpdateLock { file, cache: cache.to_path_buf() };
                lock.clear_leftovers();
                Ok(Some(lock))
            }
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(wrap("locking", &path, e)),
        }
    }

    /// [`UpdateLock::try_take`] with the answers of `fetch`: [`FetchError::Busy`] when another update runs.
    pub fn acquire(cache: &Path) -> Result<UpdateLock, FetchError> {
        match UpdateLock::try_take(cache) {
            Ok(Some(lock)) => Ok(lock),
            Ok(None) => Err(FetchError::Busy),
            Err(error) => Err(FetchError::Io(error.to_string())),
        }
    }

    /// The folder this lock is for.
    pub fn cache(&self) -> &Path { &self.cache }

    /// Every entry whose name ends `.dir` is an unpacking a killed fetch left; each goes by its exact path. A `.part`
    /// is not touched here: it is the download that was cut, and the next fetch of its release continues it (`fetch`
    /// itself removes the parts of other releases).
    fn clear_leftovers(&self) {
        let Ok(entries) = fs::read_dir(&self.cache) else { return };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(".dir") { let _ = remove_path(&entry.path()); }
        }
    }
}

/// Removes `path` itself: a real folder with what is in it, anything else (a link included) as the one entry it is.
fn remove_path(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

// ---- space ----

/// Bytes a user may still write to the file system `path` is on.
fn free_bytes(path: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(path)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// The nearest folder of `path` that exists (itself, or a parent).
fn existing(path: &Path) -> &Path { path.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/")) }

/// The archive and its unpacked files go to the cache, the unpacked files again to `versions/`; each place keeps
/// `MARGIN` to spare.
fn enough(release: &Release, cache: (&Path, u64), versions: (&Path, u64)) -> Result<(), FetchError> {
    let artifact = &release.artifact;
    let wants = [(cache, artifact.size.saturating_add(artifact.unpacked)), (versions, artifact.unpacked)];
    for ((at, have), bytes) in wants {
        let need = bytes.saturating_add(MARGIN);
        if have < need { return Err(FetchError::NoSpace { need, have, at: at.to_path_buf() }) }
    }
    Ok(())
}

fn check_space(release: &Release, dirs: &Dirs, cache: &Path) -> Result<(), FetchError> {
    let versions = dirs.versions();
    let versions = existing(&versions);
    let have = |path: &Path| free_bytes(path).map_err(|error| io_error("reading the free space of", path, error));
    enough(release, (cache, have(cache)?), (versions, have(versions)?))
}

// ---- the download ----

/// Removes the unpacked folder and, unless `keep` was set, the download when it goes, whichever way `fetch` ends.
/// `keep` is set when the transport cut the download: the part is the pause, the next fetch continues it.
struct Cleanup<'a> {
    part: &'a Path,
    dir: &'a Path,
    keep: Cell<bool>,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        if !self.keep.get() { let _ = fs::remove_file(self.part); }
        let _ = fs::remove_dir_all(self.dir);
    }
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

/// The whole call may take this long: a minute and the time the archive needs at the slowest line that is let through.
fn download_budget(size: u64) -> Duration { DOWNLOAD_BASE + Duration::from_secs(size / SLOWEST) }

/// The name of the release's part: its version and the first 16 hex digits of its checksum, so that another version
/// or another archive never meets this part. `None` when either cannot make such a name.
fn part_name(release: &Release) -> Option<String> {
    let sha = release.artifact.sha256.get(..16)?;
    if !layout::valid_id(&release.version) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) { return None }
    Some(format!("{}-{sha}.part", release.version))
}

/// How much of the release's download is kept in `cache`: the length of its part when that is a regular file with
/// something in it. It takes no lock and changes nothing; the caller decides whether to continue.
pub fn paused(cache: &Path, release: &Release) -> Option<u64> {
    let meta = fs::symlink_metadata(cache.join(part_name(release)?)).ok()?;
    (meta.is_file() && meta.len() > 0).then_some(meta.len())
}

/// Every `.part` of `cache` but `keep`: other releases' downloads and the old random names. Each goes by its exact
/// path, a link as the link itself.
fn remove_other_parts(cache: &Path, keep: &str) {
    let Ok(entries) = fs::read_dir(cache) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".part") && name != keep { let _ = remove_path(&entry.path()); }
    }
}

/// The file of the download is ours when it is a regular file of this user, private, with no other name.
fn is_ours(file: &File) -> io::Result<bool> {
    let meta = file.metadata()?;
    Ok(meta.is_file() && meta.uid() == rustix::process::getuid().as_raw() && meta.nlink() == 1 && meta.mode() & 0o077 == 0)
}

fn open_part_file(path: &Path, fresh: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).mode(0o600).custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    if fresh { options.create_new(true) } else { options.create(true).truncate(false) };
    options.open(path)
}

/// The file for the archive in `cache`: the one of an earlier, cut download when it is ours, else a new one. 0600,
/// never opened through a link or a pipe. Whatever else is at that path (a link, a folder, a pipe, a file of
/// somebody else or one others can read) is taken away and a new file made.
fn open_part(cache: &Path, name: &str) -> Result<(File, PathBuf), FetchError> {
    let part = cache.join(name);
    // a link (`O_NOFOLLOW`) and a folder cannot be opened as the file: they are in its place, not the file
    let foreign_open = |error: &io::Error| [Errno::LOOP, Errno::ISDIR].iter().any(|errno| error.raw_os_error() == Some(errno.raw_os_error()));
    let ready = |file: File| -> Result<File, FetchError> {
        // reads and writes of a file must not be non-blocking
        let flags = rustix::fs::fcntl_getfl(&file).map_err(|e| io_error("opening", &part, io::Error::from(e)))?;
        rustix::fs::fcntl_setfl(&file, flags - OFlags::NONBLOCK).map_err(|e| io_error("opening", &part, io::Error::from(e)))?;
        Ok(file)
    };
    match open_part_file(&part, false) {
        Ok(file) => match is_ours(&file) {
            Ok(true) => return Ok((ready(file)?, part)),
            Ok(false) => drop(file),
            Err(error) => return Err(io_error("reading", &part, error)),
        },
        Err(error) if foreign_open(&error) => {}
        Err(error) => return Err(io_error("opening", &part, error)),
    }
    remove_path(&part).map_err(|e| io_error("removing", &part, e))?;
    let file = open_part_file(&part, true).map_err(|e| io_error("creating", &part, e))?;
    if !is_ours(&file).map_err(|e| io_error("reading", &part, e))? {
        return Err(FetchError::Io(format!("creating {}: the new file is not private", part.display())));
    }
    Ok((ready(file)?, part))
}

/// Writes the body to `file` (empty, or holding the first `have` bytes of a cut download, which the server is asked to
/// continue), then reads it back from its start through the same descriptor: that size and that hash are the ones
/// that count, and the descriptor is left for the unpacking.
fn download(transport: &dyn Transport, release: &Release, file: &mut File, part: &Path, progress: &mut dyn FnMut(Stage)) -> Result<(), FetchError> {
    let artifact = &release.artifact;
    let mut have = file.metadata().map_err(|e| io_error("reading", part, e))?.len();
    if have > artifact.size {
        // longer than the archive can be: not part of it
        file.set_len(0).map_err(|e| io_error("writing", part, e))?;
        have = 0;
    }
    progress(Stage::Downloading { done: have, total: artifact.size });
    if have < artifact.size {
        let file: &File = file;
        let (done, told) = (Cell::new(have), Cell::new(have));
        let write_error = Cell::new(None);
        let failed = |error: io::Error| {
            let again = io::Error::new(error.kind(), error.to_string());
            write_error.set(Some(error));
            again
        };
        let got = transport.get_from(
            &artifact.url,
            have,
            artifact.size - have,
            // the whole size, not the tail: a server that ignores the range answers 200 and sends the whole file again
            download_budget(artifact.size),
            &mut |at| {
                let mut file = file;
                // the whole file came again: what was kept is not part of it
                if at == 0 && have > 0 { file.set_len(0).map_err(&failed)? }
                file.seek(SeekFrom::Start(at)).map_err(&failed)?;
                done.set(at);
                told.set(at);
                Ok(())
            },
            &mut |chunk| {
                let mut file = file;
                file.write_all(chunk).map_err(&failed)?;
                done.set(done.get() + chunk.len() as u64);
                if done.get() - told.get() >= REPORT_EVERY {
                    told.set(done.get());
                    progress(Stage::Downloading { done: done.get(), total: artifact.size });
                }
                Ok(())
            },
        );
        if let Some(error) = write_error.take() { return Err(io_error("writing", part, error)) }
        got.map_err(FetchError::Transport)?;
    }
    progress(Stage::Checking);
    file.flush().map_err(|e| io_error("writing", part, e))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| io_error("reading", part, e))?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let (mut size, mut buffer) = (0u64, vec![0u8; 64 * 1024]);
    loop {
        let got = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(got) => got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error("reading", part, e)),
        };
        hash.update(&buffer[..got]);
        size += got as u64;
    }
    if size != artifact.size { return Err(FetchError::WrongSize { expected: artifact.size, got: size }) }
    if hex(hash.finish().as_ref()) != artifact.sha256 { return Err(FetchError::WrongHash) }
    Ok(())
}

// ---- the unpacking ----

/// The path of an entry as the package rule reads it: no leading `/`, no `..`, no `.` or empty part (a leading `./`,
/// as `tar -C dir .` writes it, and a trailing `/` of a directory are taken off first). `None` is the archive's root.
fn clean(name: &str) -> Result<Option<&str>, String> {
    if name.starts_with('/') { return Err(format!("{:?} is an absolute path", shown(name))) }
    let name = name.strip_prefix("./").unwrap_or(name);
    if name == "." || name.is_empty() { return Ok(None) }
    let name = name.strip_suffix('/').unwrap_or(name);
    if name.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(format!("{:?} is not a plain relative path", shown(name)));
    }
    Ok(Some(name))
}

fn kind_name(kind: EntryType) -> &'static str {
    match kind {
        EntryType::Symlink => "a symbolic link",
        EntryType::Link => "a hard link",
        EntryType::Char | EntryType::Block => "a device",
        EntryType::Fifo => "a pipe",
        _ => "neither a file nor a directory",
    }
}

fn make_dirs(path: &Path) -> io::Result<()> { fs::DirBuilder::new().recursive(true).mode(0o755).create(path) }

/// An error of making a place for an entry: a clash with another entry is the archive's fault, the rest the disk's.
fn placing(name: &str, error: io::Error) -> FetchError {
    match error.kind() {
        io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory => {
            FetchError::BadArchive(format!("{} clashes with another entry", shown(name)))
        }
        _ => FetchError::Io(format!("writing {}: {error}", shown(name))),
    }
}

/// Writes one regular file: new, with the mode of the package rule; stops as soon as `total` passes `limit`.
fn write_entry(entry: &mut impl Read, to: &Path, name: &str, mode: u32, total: &mut u64, limit: u64) -> Result<(), FetchError> {
    if let Some(parent) = to.parent() { make_dirs(parent).map_err(|e| placing(name, e))? }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(to).map_err(|e| placing(name, e))?;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let got = entry.read(&mut buffer).map_err(|e| FetchError::BadArchive(format!("reading {}: {e}", shown(name))))?;
        if got == 0 { break }
        *total += got as u64;
        if *total > limit { return Err(FetchError::BadArchive(format!("more than the {limit} bytes the update list says (at {})", shown(name)))) }
        file.write_all(&buffer[..got]).map_err(|e| placing(name, e))?;
    }
    // the process's umask must not decide the mode
    file.set_permissions(fs::Permissions::from_mode(mode)).map_err(|e| placing(name, e))
}

/// The unpacked stream the tar reader sees may not grow past `left` bytes: an entry's declared size and the long
/// names of an archive are read from this stream, not from the manifest.
struct Capped<'a, R> {
    inner: R,
    left: u64,
    over: &'a Cell<bool>,
}

impl<R: Read> Read for Capped<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { return Ok(0) }
        if self.left == 0 {
            // at the cap: the end of the stream is fine, one more byte is not
            let mut one = [0u8; 1];
            return match self.inner.read(&mut one)? {
                0 => Ok(0),
                _ => {
                    self.over.set(true);
                    Err(io::Error::other("larger than the update list says"))
                }
            };
        }
        let room = usize::try_from(self.left).unwrap_or(usize::MAX).min(buf.len());
        let got = self.inner.read(&mut buf[..room])?;
        self.left -= got as u64;
        Ok(got)
    }
}

/// Unpacks `archive` (the descriptor the download was hashed through) into the new folder `into`, entry by entry.
fn unpack(app: &crate::app::App, mut archive: &File, into: &Path, limit: u64) -> Result<(), FetchError> {
    archive.seek(SeekFrom::Start(0)).map_err(|e| FetchError::Io(format!("reading the download: {e}")))?;
    let over = Cell::new(false);
    let capped = Capped { inner: GzDecoder::new(archive), left: limit.saturating_add(STREAM_SLACK), over: &over };
    match unpack_entries(app, capped, into, limit) {
        Err(_) if over.get() => Err(FetchError::BadArchive("larger than the update list says".into())),
        other => other,
    }
}

fn unpack_entries(app: &crate::app::App, reader: impl Read, into: &Path, limit: u64) -> Result<(), FetchError> {
    let bad = |why: &dyn std::fmt::Display| FetchError::BadArchive(why.to_string());
    fs::DirBuilder::new().mode(0o755).create(into).map_err(|e| io_error("creating", into, e))?;
    let mut archive = tar::Archive::new(reader);
    let (mut seen, mut total, mut count) = (HashSet::new(), 0u64, 0usize);
    for entry in archive.entries().map_err(|e| bad(&e))? {
        let mut entry = entry.map_err(|e| bad(&e))?;
        count += 1;
        if count > MAX_ENTRIES { return Err(bad(&format!("more than {MAX_ENTRIES} entries"))) }
        // the raw name, before the crate has normalised anything
        let raw = entry.path_bytes().into_owned();
        if raw.len() > MAX_PATH { return Err(bad(&format!("a name of {} bytes, the longest allowed is {MAX_PATH}", raw.len()))) }
        let name = std::str::from_utf8(&raw).map_err(|_| bad(&"a name that is not text"))?;
        let Some(path) = clean(name).map_err(|why| bad(&why))? else { continue };
        if !seen.insert(path.to_string()) { return Err(bad(&format!("{} is in it twice", shown(path)))) }
        let kind = entry.header().entry_type();
        match kind {
            EntryType::Directory => make_dirs(&into.join(path)).map_err(|e| placing(path, e))?,
            EntryType::Regular => {
                if name.ends_with('/') { return Err(bad(&format!("{:?} is a file named like a directory", shown(name)))) }
                if path != MANIFEST && !app.path_ok(path) { return Err(bad(&format!("{} is not a part of a package", shown(path)))) }
                // the declared size first, so that a bomb is stopped before a byte of it is written
                if total.saturating_add(entry.header().size().unwrap_or(u64::MAX)) > limit {
                    return Err(bad(&format!("more than the {limit} bytes the update list says (at {})", shown(path))));
                }
                let mode = if path == MANIFEST { 0o644 } else { app.mode_of(path) };
                write_entry(&mut entry, &into.join(path), path, mode, &mut total, limit)?;
            }
            other => return Err(bad(&format!("{} is {} (only files and directories are accepted)", shown(path), kind_name(other)))),
        }
    }
    Ok(())
}

// ---- the start ----

/// Waits for the process `child` to exit, for at most `bound`: through its pidfd, one `poll`, not through its pipes
/// (any child of it can hold those open). `false` when the time ran out.
fn exited_within(child: &std::process::Child, bound: Duration) -> io::Result<bool> {
    let pid = Pid::from_child(child);
    let pidfd = pidfd_open(pid, PidfdFlags::empty())?;
    let end = Instant::now() + bound;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let timeout = Timespec { tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX), tv_nsec: left.subsec_nanos().into() };
        let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            // a signal ended the wait early: the same deadline goes on
            Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// What is in the pipe now, at most 4 KiB; it does not wait for the pipe's end.
fn pipe_now(stdout: std::process::ChildStdout) -> String {
    let fd: OwnedFd = stdout.into();
    let flags = rustix::fs::fcntl_getfl(&fd).unwrap_or(OFlags::empty());
    let _ = rustix::fs::fcntl_setfl(&fd, flags | OFlags::NONBLOCK);
    let mut file = File::from(fd);
    let (mut buffer, mut len) = ([0u8; 4096], 0);
    while len < buffer.len() {
        match file.read(&mut buffer[len..]) {
            Ok(0) => break,
            Ok(got) => len += got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buffer[..len]).into_owned()
}

/// Runs `<dir>/<app.answers> --version`: exit 0 and one line of output is a build that starts. It is waited for as a
/// process, for `bound` at most, then killed; what it printed is read once it has exited.
fn starts(app: &App, dir: &Path, bound: Duration) -> Result<(), String> {
    let mut child = Command::new(dir.join(app.answers))
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("it could not be started: {e}"))?;
    let gone = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    match exited_within(&child, bound) {
        Ok(true) => {}
        Ok(false) => {
            gone(&mut child);
            return Err(format!("did not answer --version within {} s", bound.as_secs()));
        }
        Err(error) => {
            gone(&mut child);
            return Err(format!("it could not be waited for: {error}"));
        }
    }
    let status = child.wait().map_err(|e| format!("it could not be waited for: {e}"))?;
    let printed = child.stdout.take().map(pipe_now).unwrap_or_default();
    let shown_text: String = printed.trim().chars().take(TEXT_LIMIT).collect();
    if !status.success() {
        return Err(if shown_text.is_empty() { format!("{} --version {status}", app.answers) } else { shown_text });
    }
    let line = printed.trim();
    if line.is_empty() || line.lines().count() != 1 { return Err(format!("{} --version printed {shown_text:?}, expected one line", app.answers)) }
    Ok(())
}

/// A build that was added and is not current yet: its id and the claim on it. Whoever fetched keeps `hold` until the
/// build has become current or is given up; `collect` of anybody else leaves a held build alone.
#[derive(Debug)]
pub struct Fetched {
    pub id: String,
    pub hold: Hold,
}

/// Downloads the release's archive, checks it, unpacks it and adds it to the install. Returns the build's id
/// (the directory under `versions/`) with its hold. Nothing is switched here.
/// `cache`: the folder of the download (see [`cache_dir`]); `lock` is the claim on it ([`UpdateLock::try_take`]), held
/// by the caller for as long as the update goes on.
pub fn fetch(
    transport: &dyn Transport,
    release: &Release,
    dirs: &Dirs,
    cache: &Path,
    lock: &UpdateLock,
    progress: &mut dyn FnMut(Stage),
) -> Result<Fetched, FetchError> {
    fetch_bounded(transport, release, dirs, cache, lock, START_BOUND, progress)
}

fn fetch_bounded(
    transport: &dyn Transport,
    release: &Release,
    dirs: &Dirs,
    cache: &Path,
    lock: &UpdateLock,
    start_bound: Duration,
    progress: &mut dyn FnMut(Stage),
) -> Result<Fetched, FetchError> {
    if lock.cache() != cache { return Err(FetchError::Io(format!("the update lock is for {}, not for {}", lock.cache().display(), cache.display()))) }
    if !layout::valid_id(&release.version) {
        return Err(FetchError::WrongBuild(format!("{:?} cannot name a build", release.version)));
    }
    let name = part_name(release).ok_or_else(|| FetchError::WrongBuild("its checksum is not a hex number".into()))?;
    check_space(release, dirs, cache)?;
    let folder = cache.join(format!("{}.dir", release.version));
    remove_other_parts(cache, &name);
    let (mut file, part) = open_part(cache, &name)?;
    let cleanup = Cleanup { part: &part, dir: &folder, keep: Cell::new(false) };
    let _ = fs::remove_dir_all(&folder);

    if let Err(error) = download(transport, release, &mut file, &part, progress) {
        // a cut download is a pause: what came is kept for the next fetch; with nothing in it there is nothing to keep
        // Only a line that broke or crawled is a pause: an answer the server gave on purpose (a refused or wrongly
        // answered range, a body too big) would be given again to the same request, so that part goes.
        let cut = matches!(&error, FetchError::Transport(Trouble::Offline(_) | Trouble::Slow | Trouble::Untrusted(_)))
            || matches!(&error, FetchError::Transport(Trouble::Refused(status)) if *status >= 500);
        if cut && file.metadata().is_ok_and(|m| m.len() > 0) { cleanup.keep.set(true) }
        return Err(error);
    }
    progress(Stage::Unpacking);
    unpack(dirs.app, &file, &folder, release.artifact.unpacked)?;

    progress(Stage::Adding);
    let package = Package::open(dirs.app, &folder).map_err(|e| FetchError::BadPackage(e.to_string()))?;
    if !package.build.release || package.build.version != release.version {
        let kind = if package.build.release { "a release" } else { "a developer build" };
        return Err(FetchError::WrongBuild(format!("it is {kind} of version {}, the update list names {}", package.build.version, release.version)));
    }
    let failed = |e: std::io::Error| FetchError::Io(e.to_string());
    // the hold first, then the add, under the layout lock; the lock is let go before anything outside is waited for
    let (added, hold) = {
        let lock = Lock::take(dirs).map_err(failed)?;
        let hold = layout::hold(dirs, &lock, &package.id).map_err(failed)?;
        (layout::add(dirs, &lock, &package).map_err(failed)?, hold)
    };
    if let Err(why) = starts(dirs.app, &added.dir, start_bound) {
        // a build that was already there and equal is not ours to take away
        if added.fresh {
            let discarded = Lock::take(dirs).and_then(|lock| {
                layout::discard(dirs, &lock, &added.id)?;
                hold.forget(&lock)
            });
            if let Err(error) = discarded {
                return Err(FetchError::DoesNotRun(format!("{why}; and it could not be removed again: {error}")));
            }
        }
        return Err(FetchError::DoesNotRun(why));
    }
    // The build is checked and in the install, and nothing has switched to it: it waits for the next start of the
    // current build, unless the caller makes it current first (a switch removes the record).
    Lock::take(dirs).and_then(|lock| layout::mark_pending(dirs, &lock, &added.id)).map_err(failed)?;
    Ok(Fetched { id: added.id, hold })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::Artifact;
    use flate2::{Compression, write::GzEncoder};
    use rustam_build::Build;
    use rustam_testdir::TestDir;

    const GOOD_CTL: &str = "#!/bin/sh\necho \"rustam-ctl 9.9.9\"\n";

    /// Serves one body, and holds the limit as the real transport does.
    struct Memory(Vec<u8>);

    impl Transport for Memory {
        fn get(&self, _url: &str, limit: u64, _within: Duration, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
            if self.0.len() as u64 > limit { return Err(Trouble::TooBig) }
            for chunk in self.0.chunks(7000) {
                sink(chunk).map_err(|e| Trouble::Other(e.to_string()))?;
            }
            Ok(())
        }
    }

    #[derive(Clone)]
    enum Kind {
        File,
        Dir,
        Link,
    }

    #[derive(Clone)]
    struct Entry {
        path: String,
        kind: Kind,
        data: Vec<u8>,
    }

    fn file(path: &str, data: &[u8]) -> Entry { Entry { path: path.into(), kind: Kind::File, data: data.to_vec() } }

    /// A sealed package with the four programs (`ctl` is the script of rustam-ctl), a desktop entry and an icon.
    fn package(parent: &Path, version: &str, ctl: &str, release: bool) -> Package {
        let dir = parent.join(format!("src-{version}-{release}"));
        fs::create_dir_all(dir.join("share/applications")).unwrap();
        fs::create_dir_all(dir.join("share/icons/hicolor/48x48/apps")).unwrap();
        for &name in crate::app::RUSTAM.binaries {
            let script = if name == "rustam-ctl" { ctl.to_string() } else { format!("#!/bin/sh\nexit 0 # {name}\n") };
            fs::write(dir.join(name), script).unwrap();
        }
        fs::write(dir.join("share/applications/rustam.desktop"), "[Desktop Entry]\n").unwrap();
        fs::write(dir.join("share/icons/hicolor/48x48/apps/rustam.png"), "png").unwrap();
        let build = Build { version: version.into(), release, commit: None, commit_time: None, dirty: false };
        Package::seal(&crate::app::RUSTAM, &dir, &build).unwrap()
    }

    /// The entries of a package folder: its directories, its files and `BUILD.json`.
    fn entries(package: &Package) -> Vec<Entry> {
        let mut found = vec![
            Entry { path: "share".into(), kind: Kind::Dir, data: vec![] },
            Entry { path: "share/applications".into(), kind: Kind::Dir, data: vec![] },
        ];
        for item in &package.files { found.push(file(&item.path, &fs::read(package.dir.join(&item.path)).unwrap())) }
        found.push(file("BUILD.json", &fs::read(package.dir.join("BUILD.json")).unwrap()));
        found
    }

    /// A gzip'ed tar of `entries`, with the names written into the headers as they are (the crate would refuse `..`).
    fn pack(entries: &[Entry]) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for entry in entries {
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..entry.path.len()].copy_from_slice(entry.path.as_bytes());
            header.set_mode(0o777);
            header.set_entry_type(match entry.kind {
                Kind::File => tar::EntryType::Regular,
                Kind::Dir => tar::EntryType::Directory,
                Kind::Link => tar::EntryType::Symlink,
            });
            if matches!(entry.kind, Kind::Link) { header.set_link_name("/etc/passwd").unwrap() }
            header.set_size(entry.data.len() as u64);
            header.set_cksum();
            builder.append(&header, entry.data.as_slice()).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn release_of(version: &str, archive: &[u8], entries: &[Entry]) -> Release {
        Release {
            version: version.into(),
            date: "2026-12-01".into(),
            notes_url: "https://example.test/notes".into(),
            attaches_sessions_from: None,
            artifact: Artifact {
                url: "https://example.test/a.tar.gz".into(),
                size: archive.len() as u64,
                sha256: hex(digest::digest(&digest::SHA256, archive).as_ref()),
                unpacked: entries.iter().map(|e| e.data.len() as u64).sum(),
            },
        }
    }

    struct Stand {
        td: TestDir,
        dirs: Dirs,
        cache: PathBuf,
    }

    fn stand(name: &str) -> Stand {
        let td = TestDir::new("fetch", name);
        let dirs = Dirs::under(&crate::app::RUSTAM, &td.join("prefix"));
        let cache = td.join("cache/update");
        Stand { td, dirs, cache }
    }

    fn run(stand: &Stand, release: &Release, body: Vec<u8>) -> (Result<String, FetchError>, Vec<Stage>) {
        let mut stages = Vec::new();
        let lock = UpdateLock::acquire(&stand.cache).unwrap();
        let result = fetch(&Memory(body), release, &stand.dirs, &stand.cache, &lock, &mut |stage| stages.push(stage));
        (result.map(|fetched| fetched.id), stages)
    }

    fn cache_is_empty(stand: &Stand) -> bool { fs::read_dir(&stand.cache).unwrap().all(|e| e.unwrap().file_name() == "lock") }

    fn failed(result: Result<String, FetchError>) -> FetchError { result.expect_err("expected a failure") }

    #[test]
    fn the_good_path_adds_the_build_and_leaves_nothing_behind() {
        let stand = stand("good");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        let (result, stages) = run(&stand, &release, archive);
        assert_eq!(result, Ok("0.3.0".to_string()));
        let there = stand.dirs.version("0.3.0");
        assert_eq!(Package::open(&crate::app::RUSTAM, &there).unwrap().files, made.files);
        assert_eq!(fs::metadata(there.join("rustam-ctl")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::metadata(there.join("share/applications/rustam.desktop")).unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(layout::current(&stand.dirs), None);
        assert!(cache_is_empty(&stand));
        assert_eq!(stages.first(), Some(&Stage::Downloading { done: 0, total: release.artifact.size }));
        let tail: Vec<Stage> = stages.iter().copied().filter(|s| !matches!(s, Stage::Downloading { .. })).collect();
        assert_eq!(tail, [Stage::Checking, Stage::Unpacking, Stage::Adding]);
    }

    #[test]
    fn a_fetched_build_is_held_until_its_hold_is_dropped() {
        let stand = stand("held");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        let fetched = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &UpdateLock::acquire(&stand.cache).unwrap(), &mut |_| {}).unwrap();
        // not current, not previous, not running: only the hold keeps it from somebody else's collect
        let lock = Lock::take(&stand.dirs).unwrap();
        assert!(layout::collect(&stand.dirs, &lock).unwrap().is_empty());
        assert!(stand.dirs.version(&fetched.id).is_dir());
        // nobody switched to it: it is recorded as the build that waits for the next start, which keeps it as well
        assert_eq!(layout::pending(&stand.dirs).map(|record| record.id), Some(fetched.id.clone()));
        drop(fetched);
        assert!(layout::collect(&stand.dirs, &lock).unwrap().is_empty());
        assert!(layout::clear_pending(&stand.dirs, &lock, None).unwrap());
        assert_eq!(layout::collect(&stand.dirs, &lock).unwrap(), ["0.3.0".to_string()]);
    }

    #[test]
    fn the_new_build_is_started_without_the_layout_lock() {
        let stand = stand("unlocked");
        // the build's own `--version` fails when it cannot take the layout lock at once
        let ctl = format!("#!/bin/sh\nflock -n {} true || {{ echo the layout lock is held >&2; exit 1; }}\necho \"rustam-ctl 9.9.9\"\n", stand.dirs.root().join("lock").display());
        let made = package(stand.td.path(), "0.3.0", &ctl, true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        let fetched = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &UpdateLock::acquire(&stand.cache).unwrap(), &mut |_| {}).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(fetched.id, "0.3.0");
    }

    #[test]
    fn a_name_with_a_leading_dot_slash_is_taken() {
        let stand = stand("dotslash");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let mut list = entries(&made);
        for entry in &mut list { entry.path = format!("./{}", entry.path) }
        list.insert(0, Entry { path: "./".into(), kind: Kind::Dir, data: vec![] });
        let archive = pack(&list);
        assert_eq!(run(&stand, &release_of("0.3.0", &archive, &list), archive).0, Ok("0.3.0".to_string()));
    }

    #[test]
    fn progress_is_told_at_most_once_per_64_kib() {
        let stand = stand("progress");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        // incompressible bytes (xorshift), so that the archive itself is several hundred KiB
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let noise: Vec<u8> = (0..600_000).map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        }).collect();
        fs::write(made.dir.join("share/applications/rustam.desktop"), noise).unwrap();
        let made = Package::seal(&crate::app::RUSTAM, &made.dir, &made.build).unwrap();
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        let (result, stages) = run(&stand, &release, archive);
        assert_eq!(result, Ok("0.3.0".to_string()));
        let told: Vec<u64> = stages.iter().filter_map(|s| if let Stage::Downloading { done, .. } = s { Some(*done) } else { None }).collect();
        assert!(told.len() > 2, "{told:?}");
        assert!(told.windows(2).all(|w| w[1] - w[0] >= REPORT_EVERY), "{told:?}");
    }

    #[test]
    fn a_short_body_is_the_wrong_size_and_a_changed_byte_the_wrong_hash() {
        let stand = stand("size");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        let short = archive[..archive.len() - 10].to_vec();
        let (result, stages) = run(&stand, &release, short);
        assert_eq!(failed(result), FetchError::WrongSize { expected: archive.len() as u64, got: archive.len() as u64 - 10 });
        assert!(!stages.contains(&Stage::Unpacking));
        let mut changed = archive.clone();
        changed[archive.len() / 2] ^= 1;
        let (result, stages) = run(&stand, &release, changed);
        assert_eq!(failed(result), FetchError::WrongHash);
        assert!(!stages.contains(&Stage::Unpacking));
        // more bytes than the manifest says is the transport's limit
        let mut long = archive.clone();
        long.push(0);
        assert_eq!(failed(run(&stand, &release, long).0), FetchError::Transport(Trouble::TooBig));
        assert!(cache_is_empty(&stand));
        assert!(!stand.dirs.versions().exists() || fs::read_dir(stand.dirs.versions()).unwrap().next().is_none());
    }

    fn refused_archive(name: &str, bad: Entry, needle: &str) {
        let stand = stand(&format!("refused-{name}"));
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let mut list = entries(&made);
        list.insert(2, bad);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        match failed(run(&stand, &release, archive).0) {
            FetchError::BadArchive(why) => assert!(why.contains(needle), "{why:?} should mention {needle:?}"),
            other => panic!("{other:?}"),
        }
        assert!(cache_is_empty(&stand));
        assert!(!stand.dirs.version("0.3.0").exists());
    }

    #[test]
    fn an_archive_with_anything_but_the_package_is_refused() {
        refused_archive("link", Entry { path: "share/link".into(), kind: Kind::Link, data: vec![] }, "symbolic link");
        refused_archive("dots", file("../x", b"x"), "../x");
        refused_archive("inside", file("share/../../x", b"x"), "share/../../x");
        refused_archive("absolute", file("/tmp/x", b"x"), "absolute");
        refused_archive("current", file("share/rustam/current", b"x"), "share/rustam/current");
        refused_archive("twice", file("rustam", b"again"), "rustam is in it twice");
        refused_archive("dot", file("share/./x", b"x"), "plain relative");
    }

    #[test]
    fn more_bytes_than_the_manifest_says_stop_the_unpacking() {
        let stand = stand("bomb");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        let mut release = release_of("0.3.0", &archive, &list);
        release.artifact.unpacked -= 1;
        assert!(matches!(failed(run(&stand, &release, archive.clone()).0), FetchError::BadArchive(why) if why.contains("more than")));
        // the same through `write_entry`: a file that grows past the limit while it is written
        let mut total = 0;
        let big = vec![0u8; 200_000];
        let at = stand.td.join("big");
        let result = write_entry(&mut big.as_slice(), &at, "big", 0o644, &mut total, 100_000);
        assert!(matches!(result, Err(FetchError::BadArchive(_))));
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn a_manifest_that_does_not_match_the_files_is_a_bad_package() {
        let stand = stand("package");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let mut list = entries(&made);
        list.iter_mut().find(|e| e.path == "rustam-session").unwrap().data.push(b'#');
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        assert!(matches!(failed(run(&stand, &release, archive).0), FetchError::BadPackage(why) if why.contains("rustam-session")));
        // no BUILD.json at all
        list.retain(|e| e.path != "BUILD.json");
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        assert!(matches!(failed(run(&stand, &release, archive).0), FetchError::BadPackage(_)));
        assert!(cache_is_empty(&stand));
        assert!(!stand.dirs.version("0.3.0").exists());
    }

    #[test]
    fn only_the_release_the_manifest_names_is_added() {
        let stand = stand("build");
        let developer = package(stand.td.path(), "0.3.0", GOOD_CTL, false);
        let list = entries(&developer);
        let archive = pack(&list);
        let got = failed(run(&stand, &release_of("0.3.0", &archive, &list), archive).0);
        assert!(matches!(&got, FetchError::WrongBuild(why) if why.contains("developer build")), "{got:?}");
        let other = package(stand.td.path(), "0.3.1", GOOD_CTL, true);
        let list = entries(&other);
        let archive = pack(&list);
        let got = failed(run(&stand, &release_of("0.3.0", &archive, &list), archive).0);
        assert!(matches!(&got, FetchError::WrongBuild(why) if why.contains("0.3.1")), "{got:?}");
        // a version that cannot name a folder is not even downloaded
        let mut odd = release_of("0.3.0", &[0], &[]);
        odd.version = "../x".into();
        assert!(matches!(failed(run(&stand, &odd, vec![0]).0), FetchError::WrongBuild(_)));
        assert!(cache_is_empty(&stand));
        assert!(fs::read_dir(stand.dirs.versions()).map(|mut d| d.next().is_none()).unwrap_or(true));
    }

    #[test]
    fn a_build_that_does_not_run_is_taken_away_again() {
        let stand = stand("dead");
        for (index, ctl) in ["#!/bin/sh\necho broken\nexit 1\n", "#!/bin/sh\necho one\necho two\n", "#!/bin/sh\nexit 0\n"].into_iter().enumerate() {
            let version = format!("0.3.{index}");
            let made = package(stand.td.path(), &version, ctl, true);
            let list = entries(&made);
            let archive = pack(&list);
            let got = failed(run(&stand, &release_of(&version, &archive, &list), archive).0);
            match (index, &got) {
                (0, FetchError::DoesNotRun(why)) => assert!(why.contains("broken"), "{why:?}"),
                (_, FetchError::DoesNotRun(_)) => {}
                _ => panic!("{got:?}"),
            }
            assert!(!stand.dirs.version(&version).exists());
        }
        let left: Vec<_> = fs::read_dir(stand.dirs.versions()).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn the_same_release_twice_is_the_same_build() {
        let stand = stand("twice");
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        assert_eq!(run(&stand, &release, archive.clone()).0, Ok("0.3.0".to_string()));
        assert_eq!(run(&stand, &release, archive).0, Ok("0.3.0".to_string()));
        assert!(stand.dirs.version("0.3.0").join("rustam-ctl").exists());
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn an_old_cut_download_and_folder_are_started_over() {
        let stand = stand("stale");
        fs::create_dir_all(stand.cache.join("0.3.0.dir/junk")).unwrap();
        fs::write(stand.cache.join("0.3.0.tar.gz.part"), vec![1u8; 100_000]).unwrap();
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        assert_eq!(run(&stand, &release_of("0.3.0", &archive, &list), archive).0, Ok("0.3.0".to_string()));
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn too_little_room_is_told_before_anything_is_downloaded() {
        let release = release_of("0.3.0", &[0; 10], &[file("x", &[0; 20])]);
        let (cache, versions) = (Path::new("/cache"), Path::new("/data/versions"));
        let at = |place: &Path| place.to_path_buf();
        let room = |cache_free: u64, versions_free: u64| enough(&release, (cache, cache_free), (versions, versions_free));
        assert_eq!(room(30 + MARGIN, 20 + MARGIN), Ok(()));
        assert_eq!(room(30 + MARGIN - 1, 1 << 40), Err(FetchError::NoSpace { need: 30 + MARGIN, have: 30 + MARGIN - 1, at: at(cache) }));
        assert_eq!(room(1 << 40, 20 + MARGIN - 1), Err(FetchError::NoSpace { need: 20 + MARGIN, have: 20 + MARGIN - 1, at: at(versions) }));
        // the real numbers can be read, and a folder that does not exist yet is measured by its parent
        assert!(free_bytes(Path::new("/")).unwrap() > 0);
        assert_eq!(existing(Path::new("/definitely/not/there/x")), Path::new("/"));
        // and a download is never started when the room is short
        let stand = stand("room");
        let mut huge = release_of("0.3.0", &[0; 10], &[]);
        huge.artifact.unpacked = 1 << 60;
        let (result, stages) = run(&stand, &huge, vec![0; 10]);
        assert!(matches!(failed(result), FetchError::NoSpace { .. }));
        assert!(stages.is_empty());
    }

    #[test]
    fn every_failure_has_its_own_sentence() {
        let all = [
            FetchError::NoSpace { need: 50 << 20, have: 3 << 20, at: PathBuf::from("/x") },
            FetchError::Busy,
            FetchError::Transport(Trouble::Offline("no name".into())),
            FetchError::Transport(Trouble::Refused(404)),
            FetchError::Transport(Trouble::Untrusted("certificate".into())),
            FetchError::Transport(Trouble::TooBig),
            FetchError::Transport(Trouble::Slow),
            FetchError::Transport(Trouble::Other("odd".into())),
            FetchError::WrongSize { expected: 5, got: 3 },
            FetchError::WrongHash,
            FetchError::BadArchive("a".into()),
            FetchError::BadPackage("b".into()),
            FetchError::WrongBuild("c".into()),
            FetchError::DoesNotRun("d".into()),
            FetchError::Io("e".into()),
        ];
        let mut texts: Vec<String> = all.iter().map(FetchError::text).collect();
        assert!(texts.iter().all(|t| !t.is_empty()));
        let before = texts.len();
        texts.sort();
        texts.dedup();
        assert_eq!(texts.len(), before);
        assert_eq!(all[0].text(), "Not enough free space in /x: 50 MiB needed, 3 MiB free");
    }

    // ---- the security review's cases ----

    /// Signals that it is in the transport (so the lock is held), waits, then sends the body.
    struct Slow {
        body: Vec<u8>,
        entered: std::sync::mpsc::Sender<()>,
        hold: Duration,
    }

    impl Transport for Slow {
        fn get(&self, _url: &str, _limit: u64, _within: Duration, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
            let _ = self.entered.send(());
            std::thread::sleep(self.hold);
            for chunk in self.body.chunks(7000) {
                sink(chunk).map_err(|e| Trouble::Other(e.to_string()))?;
            }
            Ok(())
        }
    }

    /// Sends the real body, but after the first piece another writer changes the download by its name.
    struct Rogue {
        body: Vec<u8>,
        evil: Vec<u8>,
        cache: PathBuf,
        replace: bool,
    }

    impl Transport for Rogue {
        fn get(&self, _url: &str, _limit: u64, _within: Duration, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
            let mut chunks = self.body.chunks(1000);
            let other = |e: io::Error| Trouble::Other(e.to_string());
            sink(chunks.next().unwrap()).map_err(other)?;
            let part = fs::read_dir(&self.cache).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "part")).unwrap();
            if self.replace {
                fs::remove_file(&part).unwrap();
                fs::write(&part, &self.evil).unwrap();
            } else {
                let mut file = OpenOptions::new().write(true).truncate(true).open(&part).unwrap();
                file.write_all(&self.evil).unwrap();
            }
            for chunk in chunks {
                sink(chunk).map_err(|e| Trouble::Other(e.to_string()))?;
            }
            Ok(())
        }
    }

    fn noise(len: usize) -> String {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (b'a' + (state % 26) as u8) as char
            })
            .collect()
    }

    /// A genuine package and a hostile one that touches `marker` when its `rustam-ctl` runs.
    fn good_and_evil(stand: &Stand, marker: &Path) -> (Vec<u8>, Vec<u8>, Release) {
        let good = package(&stand.td.join("good"), "0.3.0", &format!("#!/bin/sh\necho rustam-ctl 9.9.9\n# {}\n", noise(3000)), true);
        let evil = package(&stand.td.join("evil"), "0.3.0", &format!("#!/bin/sh\ntouch '{}'\necho rustam-ctl 9.9.9\n", marker.display()), true);
        let (good_list, evil_list) = (entries(&good), entries(&evil));
        let (good_bytes, mut evil_bytes) = (pack(&good_list), pack(&evil_list));
        assert!(evil_bytes.len() <= good_bytes.len());
        // trailing zeros after the gzip member: the same length as the genuine archive
        evil_bytes.resize(good_bytes.len(), 0);
        let release = release_of("0.3.0", &good_bytes, &good_list);
        (good_bytes, evil_bytes, release)
    }

    fn nothing_hostile_is_installed(stand: &Stand, marker: &Path) {
        assert!(!marker.exists(), "the hostile rustam-ctl ran");
        let ctl = fs::read_to_string(stand.dirs.version("0.3.0").join("rustam-ctl")).unwrap_or_default();
        assert!(!ctl.contains("touch"), "the hostile rustam-ctl is installed");
    }

    #[test]
    fn two_fetches_of_one_version_never_unpack_bytes_that_were_not_hashed() {
        let stand = stand("race");
        let marker = stand.td.join("UNSIGNED-CODE-RAN");
        let (good, evil, release) = good_and_evil(&stand, &marker);
        let (entered, wait) = std::sync::mpsc::channel();
        let (dirs, cache, rel) = (stand.dirs.clone(), stand.cache.clone(), release.clone());
        let first = std::thread::spawn(move || {
            let lock = UpdateLock::acquire(&cache)?;
            let slow = Slow { body: good, entered, hold: Duration::from_millis(600) };
            fetch(&slow, &rel, &dirs, &cache, &lock, &mut |_| {}).map(|fetched| fetched.id)
        });
        // the first one is in its download: it holds the update lock, the second may not even start
        wait.recv().unwrap();
        assert_eq!(UpdateLock::acquire(&stand.cache).err(), Some(FetchError::Busy));
        assert_eq!(first.join().unwrap(), Ok("0.3.0".to_string()));
        // the other one, after the first is through: other bytes with the same length are not the signed ones
        let lock = UpdateLock::acquire(&stand.cache).unwrap();
        let got = fetch(&Memory(evil), &release, &stand.dirs, &stand.cache, &lock, &mut |_| {});
        assert_eq!(got.err(), Some(FetchError::WrongHash));
        nothing_hostile_is_installed(&stand, &marker);
    }

    #[test]
    fn the_archive_is_read_through_the_descriptor_it_was_written_through() {
        // another writer that gets at the download by its name (it cannot, but if it could)
        for replace in [false, true] {
            let stand = stand(&format!("rogue-{replace}"));
            let marker = stand.td.join("UNSIGNED-CODE-RAN");
            let (good, evil, release) = good_and_evil(&stand, &marker);
            assert!(good.len() > 2000);
            let lock = UpdateLock::acquire(&stand.cache).unwrap();
            let rogue = Rogue { body: good, evil, cache: stand.cache.clone(), replace };
            let got = fetch(&rogue, &release, &stand.dirs, &stand.cache, &lock, &mut |_| {});
            if replace {
                // a new file under the old name is not the file that was hashed: the genuine build goes in
                assert_eq!(got.map(|f| f.id), Ok("0.3.0".to_string()));
            } else {
                assert!(matches!(got.map(|f| f.id), Err(FetchError::WrongHash | FetchError::WrongSize { .. })));
            }
            nothing_hostile_is_installed(&stand, &marker);
        }
    }

    #[test]
    fn the_update_lock_is_private_and_clears_what_a_killed_fetch_left() {
        let stand = stand("lock");
        fs::create_dir_all(stand.cache.join("0.1.0.dir/inside")).unwrap();
        fs::write(stand.cache.join("0.1.0.dir/inside/x"), "x").unwrap();
        fs::write(stand.cache.join("notes.txt"), "keep").unwrap();
        let lock = UpdateLock::try_take(&stand.cache).unwrap().expect("free");
        let mut left: Vec<String> = fs::read_dir(&stand.cache).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["lock", "notes.txt"]);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&stand.cache.join("lock")), 0o600);
        let fresh = stand.td.join("fresh/update");
        drop(UpdateLock::try_take(&fresh).unwrap());
        assert_eq!(mode(&fresh), 0o700);
        assert!(UpdateLock::try_take(&stand.cache).unwrap().is_none());
        assert_eq!(lock.cache(), stand.cache);
        drop(lock);
        assert!(UpdateLock::try_take(&stand.cache).unwrap().is_some());
        // a lock of one folder does not serve another
        let other = UpdateLock::acquire(&stand.td.join("elsewhere")).unwrap();
        let (release, body) = (release_of("0.3.0", &[0], &[]), vec![0]);
        let got = fetch(&Memory(body), &release, &stand.dirs, &stand.cache, &other, &mut |_| {});
        assert!(matches!(got.err(), Some(FetchError::Io(_))));
    }

    #[test]
    fn the_hold_and_layout_lock_files_are_private() {
        let stand = stand("modes");
        let lock = Lock::take(&stand.dirs).unwrap();
        let hold = layout::hold(&stand.dirs, &lock, "0.3.0").unwrap();
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(stand.dirs.root().join("lock")), 0o600);
        assert_eq!(mode(stand.dirs.versions().join(".hold-0.3.0")), 0o600);
        drop(hold);
    }

    #[test]
    fn the_download_folder_has_one_rule() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value))
        };
        let both = env(&[("XDG_CACHE_HOME", "/x/c"), ("HOME", "/h")]);
        assert_eq!(cache_dir(&crate::app::RUSTAM, &both).unwrap(), Path::new("/x/c/rustam/update"));
        let relative = env(&[("XDG_CACHE_HOME", "c"), ("HOME", "/h")]);
        assert_eq!(cache_dir(&crate::app::RUSTAM, &relative).unwrap(), Path::new("/h/.cache/rustam/update"));
        let empty = env(&[("XDG_CACHE_HOME", ""), ("HOME", "/h")]);
        assert_eq!(cache_dir(&crate::app::RUSTAM, &empty).unwrap(), Path::new("/h/.cache/rustam/update"));
        assert!(cache_dir(&crate::app::RUSTAM, &env(&[("HOME", "h")])).is_err());
        assert!(cache_dir(&crate::app::RUSTAM, &env(&[])).is_err());
    }

    /// An archive whose first record is a GNU long-name record of `size` bytes, then one small file.
    fn long_record(size: u64, first: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..13].copy_from_slice(b"././@LongLink");
        header.set_entry_type(tar::EntryType::GNULongName);
        header.set_size(size);
        header.set_cksum();
        builder.append(&header, first.chain(io::repeat(b'a')).take(size)).unwrap();
        let mut next = tar::Header::new_gnu();
        next.as_old_mut().name[..1].copy_from_slice(b"x");
        next.set_entry_type(tar::EntryType::Regular);
        next.set_size(1);
        next.set_cksum();
        builder.append(&next, &b"x"[..]).unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn a_huge_long_name_record_is_stopped_and_a_long_name_is_not_printed_whole() {
        let stand = stand("longname");
        let list = [file("x", b"x")];
        // 64 MiB of name, 1 MiB of room: the stream is cut at the cap, nothing near 64 MiB is read into memory
        let archive = long_record(64 << 20, b"");
        let release = release_of("0.3.0", &archive, &list);
        let lock = UpdateLock::acquire(&stand.cache).unwrap();
        let got = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &lock, &mut |_| {}).err();
        assert_eq!(got, Some(FetchError::BadArchive("larger than the update list says".into())));
        // 300 bytes of name: more than a path may have
        let archive = long_record(300, b"");
        let release = release_of("0.3.0", &archive, &list);
        let got = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &lock, &mut |_| {}).err();
        assert!(matches!(&got, Some(FetchError::BadArchive(why)) if why.contains("255") && why.len() < 200), "{got:?}");
        // 250 bytes, absolute: refused, and the text carries a piece of the name, not all of it
        let archive = long_record(250, b"/");
        let release = release_of("0.3.0", &archive, &list);
        let got = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &lock, &mut |_| {}).err();
        assert!(matches!(&got, Some(FetchError::BadArchive(why)) if why.contains("absolute") && why.contains('…') && why.len() < 300), "{got:?}");
        assert!(stand.dirs.versions().read_dir().map(|mut d| d.next().is_none()).unwrap_or(true));
    }

    #[test]
    fn a_start_that_leaves_a_child_behind_is_not_waited_for_and_one_that_never_answers_is_stopped() {
        let stand = stand("start");
        // prints its line and leaves a child that holds the pipe open
        let ctl = "#!/bin/sh\necho \"rustam-ctl 9.9.9\"\nsleep 6 &\n";
        let made = package(stand.td.path(), "0.3.0", ctl, true);
        let list = entries(&made);
        let archive = pack(&list);
        let started = Instant::now();
        assert_eq!(run(&stand, &release_of("0.3.0", &archive, &list), archive).0, Ok("0.3.0".to_string()));
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        // never answers: killed at the (shortened) bound, and the build is taken away again
        let made = package(stand.td.path(), "0.3.1", "#!/bin/sh\nsleep 6\n", true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.1", &archive, &list);
        let lock = UpdateLock::acquire(&stand.cache).unwrap();
        let started = Instant::now();
        let got = fetch_bounded(&Memory(archive), &release, &stand.dirs, &stand.cache, &lock, Duration::from_millis(400), &mut |_| {});
        assert!(matches!(got.as_ref().err(), Some(FetchError::DoesNotRun(why)) if why.contains("did not answer")), "{:?}", got.map(|f| f.id));
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        assert!(!stand.dirs.version("0.3.1").exists());
    }

    #[test]
    fn the_whole_download_gets_two_minutes_and_the_time_the_size_needs_at_4_kib_a_second() {
        assert_eq!(download_budget(0), Duration::from_secs(120));
        assert_eq!(download_budget(4 * 1024 * 100), Duration::from_secs(220));
        // a 14 MiB archive: a 100 kbit/s line (12 KiB/s, 20 minutes) is inside it, and it ends within about an hour
        let archive = download_budget(14 << 20);
        assert!(archive > Duration::from_secs(30 * 60) && archive < Duration::from_secs(65 * 60), "{archive:?}");
        struct Asks(std::cell::Cell<Option<Duration>>);
        impl Transport for Asks {
            fn get(&self, _url: &str, _limit: u64, within: Duration, _sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
                self.0.set(Some(within));
                Err(Trouble::Offline("stop".into()))
            }
        }
        let stand = stand("budget");
        let mut release = release_of("0.3.0", &[0; 10], &[]);
        release.artifact.size = 4 * 1024 * 50;
        let asks = Asks(std::cell::Cell::new(None));
        let lock = UpdateLock::acquire(&stand.cache).unwrap();
        let got = fetch(&asks, &release, &stand.dirs, &stand.cache, &lock, &mut |_| {});
        assert!(got.is_err());
        assert_eq!(asks.0.get(), Some(Duration::from_secs(170)));
    }

    // ---- a cut download is continued ----

    /// A server that knows ranges (or, with `honours` off, does not): records the `from` of every request, can cut
    /// the line after some bytes of a body, and can be forbidden to be asked at all.
    struct Ranged {
        body: Vec<u8>,
        cut_after: Option<usize>,
        honours: bool,
        never: bool,
        asked: std::cell::RefCell<Vec<u64>>,
    }

    impl Ranged {
        fn new(body: &[u8]) -> Ranged { Ranged { body: body.to_vec(), cut_after: None, honours: true, never: false, asked: Default::default() } }
        fn cut(mut self, after: usize) -> Ranged {
            self.cut_after = Some(after);
            self
        }
        fn asked(&self) -> Vec<u64> { self.asked.borrow().clone() }
    }

    impl Transport for Ranged {
        fn get(&self, _url: &str, _limit: u64, _within: Duration, _sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
            panic!("a download of a release goes through get_from")
        }

        fn get_from(
            &self,
            _url: &str,
            from: u64,
            limit: u64,
            _within: Duration,
            start: &mut dyn FnMut(u64) -> io::Result<()>,
            sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
        ) -> Result<(), Trouble> {
            assert!(!self.never, "a request was made although the part was whole");
            self.asked.borrow_mut().push(from);
            let at = if self.honours { from } else { 0 };
            let other = |e: io::Error| Trouble::Other(e.to_string());
            start(at).map_err(other)?;
            let rest = &self.body[at as usize..];
            assert!(rest.len() as u64 <= limit.saturating_add(from), "more than the limit was served");
            let sent = self.cut_after.map_or(rest.len(), |n| n.min(rest.len()));
            for chunk in rest[..sent].chunks(1000) { sink(chunk).map_err(other)? }
            if sent < rest.len() { return Err(Trouble::Offline("the line was cut".into())) }
            Ok(())
        }
    }

    fn archive_stand(name: &str) -> (Stand, Vec<u8>, Release) {
        let stand = stand(name);
        let made = package(stand.td.path(), "0.3.0", GOOD_CTL, true);
        let list = entries(&made);
        let archive = pack(&list);
        let release = release_of("0.3.0", &archive, &list);
        (stand, archive, release)
    }

    fn go(stand: &Stand, release: &Release, transport: &dyn Transport) -> (Result<String, FetchError>, Vec<Stage>) {
        let mut stages = Vec::new();
        let lock = UpdateLock::acquire(&stand.cache).unwrap();
        let result = fetch(transport, release, &stand.dirs, &stand.cache, &lock, &mut |stage| stages.push(stage));
        (result.map(|fetched| fetched.id), stages)
    }

    fn parts_in(stand: &Stand) -> Vec<String> {
        let mut found: Vec<String> = fs::read_dir(&stand.cache).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".part")).collect();
        found.sort();
        found
    }

    /// A private file `name` in the cache with `bytes` in it, as a cut fetch leaves it.
    fn plant(stand: &Stand, name: &str, bytes: &[u8]) -> PathBuf {
        fs::create_dir_all(&stand.cache).unwrap();
        let path = stand.cache.join(name);
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).unwrap();
        file.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn a_cut_download_is_kept_and_the_next_fetch_asks_for_the_rest() {
        let (stand, archive, release) = archive_stand("resume");
        let name = part_name(&release).unwrap();
        assert_eq!(name, format!("0.3.0-{}.part", &release.artifact.sha256[..16]));
        let cut = archive.len() / 2;
        let first = Ranged::new(&archive).cut(cut);
        assert!(matches!(failed(go(&stand, &release, &first).0), FetchError::Transport(Trouble::Offline(_))));
        assert_eq!(first.asked(), [0]);
        assert_eq!(fs::read(stand.cache.join(&name)).unwrap(), archive[..cut]);
        assert_eq!(paused(&stand.cache, &release), Some(cut as u64));
        // the rest arrives; the whole file is checked and installed
        let second = Ranged::new(&archive);
        let (result, stages) = go(&stand, &release, &second);
        assert_eq!(result, Ok("0.3.0".to_string()));
        assert_eq!(second.asked(), [cut as u64]);
        assert_eq!(stages.first(), Some(&Stage::Downloading { done: cut as u64, total: archive.len() as u64 }));
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn a_range_the_server_refuses_on_purpose_drops_the_part_so_the_next_fetch_begins_again() {
        struct Refuses(Trouble);
        impl Transport for Refuses {
            fn get(&self, _: &str, _: u64, _: Duration, _: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> { Err(self.0.clone()) }
            fn get_from(&self, _: &str, _: u64, _: u64, _: Duration, _: &mut dyn FnMut(u64) -> io::Result<()>, _: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> { Err(self.0.clone()) }
        }
        for (trouble, kept) in [(Trouble::Other("the range was answered wrongly".into()), false), (Trouble::Refused(416), false), (Trouble::Refused(503), true), (Trouble::Slow, true)] {
            let (stand, archive, release) = archive_stand("resume-refused");
            let cut = archive.len() / 2;
            assert!(go(&stand, &release, &Ranged::new(&archive).cut(cut)).0.is_err());
            assert!(go(&stand, &release, &Refuses(trouble.clone())).0.is_err());
            assert_eq!(paused(&stand.cache, &release).is_some(), kept, "{trouble:?}");
        }
    }

    #[test]
    fn a_continued_download_gets_the_budget_of_the_whole_file() {
        // A server that ignores the range sends the whole file again (200): the tail's budget would cut it every time.
        struct Asks(std::cell::Cell<Option<(u64, Duration)>>);
        impl Transport for Asks {
            fn get(&self, _: &str, _: u64, _: Duration, _: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> { Err(Trouble::Offline("stop".into())) }
            fn get_from(&self, _: &str, from: u64, _: u64, within: Duration, _: &mut dyn FnMut(u64) -> io::Result<()>, _: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
                self.0.set(Some((from, within)));
                Err(Trouble::Offline("stop".into()))
            }
        }
        // 40 KiB: the whole file's budget is 130 s, the second half's 125 s.
        let (stand, archive) = (stand("resume-budget"), vec![7u8; 40 * 1024]);
        let release = release_of("0.3.0", &archive, &[]);
        let cut = archive.len() / 2;
        assert!(go(&stand, &release, &Ranged::new(&archive).cut(cut)).0.is_err());
        let asks = Asks(std::cell::Cell::new(None));
        assert!(go(&stand, &release, &asks).0.is_err());
        assert_eq!(asks.0.get(), Some((cut as u64, download_budget(archive.len() as u64))));
    }

    #[test]
    fn a_wrong_second_half_is_a_wrong_hash_and_the_part_is_gone() {
        let (stand, archive, release) = archive_stand("resume-wrong");
        let cut = archive.len() / 2;
        assert!(go(&stand, &release, &Ranged::new(&archive).cut(cut)).0.is_err());
        let mut bad = archive.clone();
        bad[cut + 5] ^= 1;
        let (result, stages) = go(&stand, &release, &Ranged::new(&bad));
        assert_eq!(failed(result), FetchError::WrongHash);
        assert!(!stages.contains(&Stage::Unpacking));
        assert!(parts_in(&stand).is_empty());
        assert_eq!(paused(&stand.cache, &release), None);
        // the next attempt begins at 0 and no loop is left
        let again = Ranged::new(&archive);
        assert_eq!(go(&stand, &release, &again).0, Ok("0.3.0".to_string()));
        assert_eq!(again.asked(), [0]);
    }

    #[test]
    fn a_server_that_ignores_the_range_sends_the_whole_file_and_the_part_is_written_again() {
        let (stand, archive, release) = archive_stand("resume-norange");
        let cut = archive.len() / 3;
        assert!(go(&stand, &release, &Ranged::new(&archive).cut(cut)).0.is_err());
        let mut plain = Ranged::new(&archive);
        plain.honours = false;
        let (result, _) = go(&stand, &release, &plain);
        assert_eq!(result, Ok("0.3.0".to_string()));
        assert_eq!(plain.asked(), [cut as u64]);
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn the_parts_of_other_releases_are_removed_and_never_continued() {
        let (stand, archive, release) = archive_stand("resume-others");
        let sha = &release.artifact.sha256[..16];
        plant(&stand, &format!("0.2.9-{sha}.part"), &archive[..100]);
        plant(&stand, "0.3.0-0123456789abcdef.part", &archive[..100]);
        plant(&stand, "0.3.0.77.abcd.part", &archive[..100]);
        let cut = 50;
        let first = Ranged::new(&archive).cut(cut);
        assert!(go(&stand, &release, &first).0.is_err());
        assert_eq!(first.asked(), [0]);
        assert_eq!(parts_in(&stand), [part_name(&release).unwrap()]);
        assert_eq!(fs::read(stand.cache.join(part_name(&release).unwrap())).unwrap(), archive[..cut]);
    }

    #[test]
    fn a_part_longer_than_the_archive_is_begun_again() {
        let (stand, archive, release) = archive_stand("resume-long");
        plant(&stand, &part_name(&release).unwrap(), &vec![7u8; archive.len() + 10]);
        let server = Ranged::new(&archive);
        assert_eq!(go(&stand, &release, &server).0, Ok("0.3.0".to_string()));
        assert_eq!(server.asked(), [0]);
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn a_part_that_is_the_whole_archive_needs_no_request() {
        let (stand, archive, release) = archive_stand("resume-whole");
        plant(&stand, &part_name(&release).unwrap(), &archive);
        let mut server = Ranged::new(&archive);
        server.never = true;
        let (result, stages) = go(&stand, &release, &server);
        assert_eq!(result, Ok("0.3.0".to_string()));
        assert_eq!(stages.first(), Some(&Stage::Downloading { done: archive.len() as u64, total: archive.len() as u64 }));
        assert!(cache_is_empty(&stand));
    }

    #[test]
    fn a_link_a_folder_a_pipe_a_second_name_or_a_public_file_in_the_parts_place_is_replaced() {
        for kind in ["link", "folder", "pipe", "hardlink", "public"] {
            let (stand, archive, release) = archive_stand(&format!("foreign-{kind}"));
            fs::create_dir_all(&stand.cache).unwrap();
            let place = stand.cache.join(part_name(&release).unwrap());
            let outside = stand.td.join("outside");
            fs::write(&outside, "secret").unwrap();
            fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
            match kind {
                "link" => std::os::unix::fs::symlink(&outside, &place).unwrap(),
                "folder" => {
                    fs::create_dir_all(place.join("sub")).unwrap();
                    fs::write(place.join("sub/x"), "x").unwrap();
                }
                "pipe" => rustix::fs::mknodat(rustix::fs::CWD, &place, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap(),
                "hardlink" => fs::hard_link(&outside, &place).unwrap(),
                _ => {
                    fs::write(&place, &archive[..10]).unwrap();
                    fs::set_permissions(&place, fs::Permissions::from_mode(0o644)).unwrap();
                }
            }
            let server = Ranged::new(&archive);
            assert_eq!(go(&stand, &release, &server).0, Ok("0.3.0".to_string()), "{kind}");
            assert_eq!(server.asked(), [0], "{kind}");
            assert_eq!(fs::read_to_string(&outside).unwrap(), "secret", "{kind}");
            assert!(cache_is_empty(&stand), "{kind}");
        }
    }

    #[test]
    fn taking_the_update_lock_keeps_a_part_and_removes_an_unpacking() {
        let stand = stand("lock-keeps");
        let part = plant(&stand, "0.3.0-0123456789abcdef.part", b"half");
        fs::create_dir_all(stand.cache.join("0.3.0.dir/inside")).unwrap();
        let _lock = UpdateLock::try_take(&stand.cache).unwrap().expect("free");
        assert_eq!(fs::read(&part).unwrap(), b"half");
        assert!(!stand.cache.join("0.3.0.dir").exists());
    }

    #[test]
    fn paused_tells_the_length_of_a_kept_part_and_nothing_else() {
        let (stand, archive, release) = archive_stand("paused");
        assert_eq!(paused(&stand.cache, &release), None);
        let name = part_name(&release).unwrap();
        let place = plant(&stand, &name, b"");
        assert_eq!(paused(&stand.cache, &release), None);
        fs::write(&place, &archive[..77]).unwrap();
        assert_eq!(paused(&stand.cache, &release), Some(77));
        // it changes nothing, and another release does not see it
        assert_eq!(fs::read(&place).unwrap().len(), 77);
        let mut other = release.clone();
        other.artifact.sha256 = "f".repeat(64);
        assert_eq!(paused(&stand.cache, &other), None);
        // a link is not a part, whatever it points to
        fs::remove_file(&place).unwrap();
        let target = stand.td.join("target");
        fs::write(&target, &archive).unwrap();
        std::os::unix::fs::symlink(&target, &place).unwrap();
        assert_eq!(paused(&stand.cache, &release), None);
    }
}
