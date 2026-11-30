//! Getting a release onto the disk: download its archive, check size and hash, unpack it by our own rules, open it as a
//! package, add it to the install and see that it starts. Nothing is switched here: `fetch` ends with a build in
//! `versions/<id>/` that nothing points to yet.
//!
//! The archive is data from the network. Its hash is checked against the signed manifest before one byte of it is read,
//! and even then it is unpacked entry by entry by this code: only files and directories, only the paths a package may
//! have, nothing twice, never more than the manifest says, and the modes come from the package rule, not from the
//! archive.

use crate::feed::{Release, Transport, Trouble};
use crate::layout::{self, Dirs, Hold, Lock, MANIFEST, Package};
use flate2::read::GzDecoder;
use ring::digest;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tar::EntryType;

/// Free space that is left over after the download and the unpacking.
const MARGIN: u64 = 16 << 20;
/// `Downloading` is told at most once per this many bytes.
const REPORT_EVERY: u64 = 64 * 1024;
/// A package has a handful of files; an archive with more entries than this is not one.
const MAX_ENTRIES: usize = 4096;
/// The longest text of a failed start that is kept.
const TEXT_LIMIT: usize = 300;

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
    Transport(Trouble),
    WrongSize { expected: u64, got: u64 },
    WrongHash,
    BadArchive(String),
    BadPackage(String),
    /// The package is not the release the manifest named.
    WrongBuild(String),
    /// Its `rustam-ctl --version` failed: the text it printed.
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
            FetchError::Transport(Trouble::TooBig) => "The download is larger than the update list says".to_string(),
            FetchError::Transport(Trouble::Refused(status)) => format!("The download was refused ({status})"),
            FetchError::Transport(Trouble::Other(why)) => format!("The download failed ({why})"),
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

/// Removes the download and its unpacked folder when it goes, whichever way `fetch` ends.
struct Cleanup<'a> {
    part: &'a Path,
    dir: &'a Path,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.part);
        let _ = fs::remove_dir_all(self.dir);
    }
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

/// Writes the body to `part` (an old file of that name is cut to nothing) and checks size, then hash.
fn download(transport: &dyn Transport, release: &Release, part: &Path, progress: &mut dyn FnMut(Stage)) -> Result<(), FetchError> {
    let artifact = &release.artifact;
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(part).map_err(|e| io_error("creating", part, e))?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let (mut done, mut told) = (0u64, 0u64);
    let mut write_error = None;
    progress(Stage::Downloading { done: 0, total: artifact.size });
    let got = transport.get(&artifact.url, artifact.size, &mut |chunk| {
        if let Err(error) = file.write_all(chunk) {
            let again = io::Error::new(error.kind(), error.to_string());
            write_error = Some(error);
            return Err(again);
        }
        hash.update(chunk);
        done += chunk.len() as u64;
        if done - told >= REPORT_EVERY {
            told = done;
            progress(Stage::Downloading { done, total: artifact.size });
        }
        Ok(())
    });
    if let Some(error) = write_error { return Err(io_error("writing", part, error)) }
    got.map_err(FetchError::Transport)?;
    progress(Stage::Checking);
    file.flush().map_err(|e| io_error("writing", part, e))?;
    if done != artifact.size { return Err(FetchError::WrongSize { expected: artifact.size, got: done }) }
    if hex(hash.finish().as_ref()) != artifact.sha256 { return Err(FetchError::WrongHash) }
    Ok(())
}

// ---- the unpacking ----

/// The path of an entry as the package rule reads it: no leading `/`, no `..`, no `.` or empty part (a leading `./`,
/// as `tar -C dir .` writes it, and a trailing `/` of a directory are taken off first). `None` is the archive's root.
fn clean(name: &str) -> Result<Option<&str>, String> {
    if name.starts_with('/') { return Err(format!("{name:?} is an absolute path")) }
    let name = name.strip_prefix("./").unwrap_or(name);
    if name == "." || name.is_empty() { return Ok(None) }
    let name = name.strip_suffix('/').unwrap_or(name);
    if name.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(format!("{name:?} is not a plain relative path"));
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
            FetchError::BadArchive(format!("{name} clashes with another entry"))
        }
        _ => FetchError::Io(format!("writing {name}: {error}")),
    }
}

/// Writes one regular file: new, with the mode of the package rule; stops as soon as `total` passes `limit`.
fn write_entry(entry: &mut impl Read, to: &Path, name: &str, mode: u32, total: &mut u64, limit: u64) -> Result<(), FetchError> {
    if let Some(parent) = to.parent() { make_dirs(parent).map_err(|e| placing(name, e))? }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(to).map_err(|e| placing(name, e))?;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let got = entry.read(&mut buffer).map_err(|e| FetchError::BadArchive(format!("reading {name}: {e}")))?;
        if got == 0 { break }
        *total += got as u64;
        if *total > limit { return Err(FetchError::BadArchive(format!("more than the {limit} bytes the update list says (at {name})"))) }
        file.write_all(&buffer[..got]).map_err(|e| placing(name, e))?;
    }
    // the process's umask must not decide the mode
    file.set_permissions(fs::Permissions::from_mode(mode)).map_err(|e| placing(name, e))
}

/// Unpacks `archive` into the new folder `into`, entry by entry.
fn unpack(archive: &Path, into: &Path, limit: u64) -> Result<(), FetchError> {
    let file = File::open(archive).map_err(|e| io_error("opening", archive, e))?;
    let bad = |why: &dyn std::fmt::Display| FetchError::BadArchive(why.to_string());
    fs::DirBuilder::new().mode(0o755).create(into).map_err(|e| io_error("creating", into, e))?;
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    let (mut seen, mut total, mut count) = (HashSet::new(), 0u64, 0usize);
    for entry in archive.entries().map_err(|e| bad(&e))? {
        let mut entry = entry.map_err(|e| bad(&e))?;
        count += 1;
        if count > MAX_ENTRIES { return Err(bad(&format!("more than {MAX_ENTRIES} entries"))) }
        // the raw name, before the crate has normalised anything
        let raw = entry.path_bytes().into_owned();
        let name = std::str::from_utf8(&raw).map_err(|_| bad(&"a name that is not text"))?;
        let Some(path) = clean(name).map_err(|why| bad(&why))? else { continue };
        if !seen.insert(path.to_string()) { return Err(bad(&format!("{path} is in it twice"))) }
        let kind = entry.header().entry_type();
        match kind {
            EntryType::Directory => make_dirs(&into.join(path)).map_err(|e| placing(path, e))?,
            EntryType::Regular => {
                if name.ends_with('/') { return Err(bad(&format!("{name:?} is a file named like a directory"))) }
                if path != MANIFEST && !layout::path_ok(path) { return Err(bad(&format!("{path} is not a part of a package"))) }
                // the declared size first, so that a bomb is stopped before a byte of it is written
                if total.saturating_add(entry.header().size().unwrap_or(u64::MAX)) > limit {
                    return Err(bad(&format!("more than the {limit} bytes the update list says (at {path})")));
                }
                let mode = if path == MANIFEST { 0o644 } else { layout::mode_of(path) };
                write_entry(&mut entry, &into.join(path), path, mode, &mut total, limit)?;
            }
            other => return Err(bad(&format!("{path} is {} (only files and directories are accepted)", kind_name(other)))),
        }
    }
    Ok(())
}

// ---- the start ----

/// Runs `<dir>/rustam-ctl --version`: exit 0 and one line of output is a build that starts.
fn starts(dir: &Path) -> Result<(), String> {
    let output = Command::new(dir.join("rustam-ctl")).arg("--version").stdin(Stdio::null()).output().map_err(|e| format!("it could not be started: {e}"))?;
    let (out, err) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let printed: String = format!("{}{}", out.trim(), err.trim()).chars().take(TEXT_LIMIT).collect();
    if !output.status.success() {
        return Err(if printed.is_empty() { format!("rustam-ctl --version {}", output.status) } else { printed });
    }
    let line = out.trim();
    if line.is_empty() || line.lines().count() != 1 { return Err(format!("rustam-ctl --version printed {printed:?}, expected one line")) }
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
/// `cache`: the folder of the download (`<XDG cache>/rustam/update`), made when missing.
pub fn fetch(
    transport: &dyn Transport,
    release: &Release,
    dirs: &Dirs,
    cache: &Path,
    progress: &mut dyn FnMut(Stage),
) -> Result<Fetched, FetchError> {
    if !layout::valid_id(&release.version) {
        return Err(FetchError::WrongBuild(format!("{:?} cannot name a build", release.version)));
    }
    fs::create_dir_all(cache).map_err(|e| io_error("creating", cache, e))?;
    check_space(release, dirs, cache)?;
    let part = cache.join(format!("{}.tar.gz.part", release.version));
    let folder = cache.join(format!("{}.dir", release.version));
    let _cleanup = Cleanup { part: &part, dir: &folder };
    let _ = fs::remove_dir_all(&folder);

    download(transport, release, &part, progress)?;
    progress(Stage::Unpacking);
    unpack(&part, &folder, release.artifact.unpacked)?;

    progress(Stage::Adding);
    let package = Package::open(&folder).map_err(|e| FetchError::BadPackage(e.to_string()))?;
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
    if let Err(why) = starts(&added.dir) {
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
    Ok(Fetched { id: added.id, hold })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::Artifact;
    use flate2::{Compression, write::GzEncoder};
    use rustam_proto::build::Build;
    use rustam_testdir::TestDir;

    const GOOD_CTL: &str = "#!/bin/sh\necho \"rustam-ctl 9.9.9\"\n";

    /// Serves one body, and holds the limit as the real transport does.
    struct Memory(Vec<u8>);

    impl Transport for Memory {
        fn get(&self, _url: &str, limit: u64, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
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
        for name in layout::BINARIES {
            let script = if name == "rustam-ctl" { ctl.to_string() } else { format!("#!/bin/sh\nexit 0 # {name}\n") };
            fs::write(dir.join(name), script).unwrap();
        }
        fs::write(dir.join("share/applications/rustam.desktop"), "[Desktop Entry]\n").unwrap();
        fs::write(dir.join("share/icons/hicolor/48x48/apps/rustam.png"), "png").unwrap();
        let build = Build { version: version.into(), release, commit: None, commit_time: None, dirty: false };
        Package::seal(&dir, &build).unwrap()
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
        let dirs = Dirs::under(&td.join("prefix"));
        let cache = td.join("cache/update");
        Stand { td, dirs, cache }
    }

    fn run(stand: &Stand, release: &Release, body: Vec<u8>) -> (Result<String, FetchError>, Vec<Stage>) {
        let mut stages = Vec::new();
        let result = fetch(&Memory(body), release, &stand.dirs, &stand.cache, &mut |stage| stages.push(stage));
        (result.map(|fetched| fetched.id), stages)
    }

    fn cache_is_empty(stand: &Stand) -> bool { fs::read_dir(&stand.cache).unwrap().next().is_none() }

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
        assert_eq!(Package::open(&there).unwrap().files, made.files);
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
        let fetched = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &mut |_| {}).unwrap();
        // not current, not previous, not running: only the hold keeps it from somebody else's collect
        let lock = Lock::take(&stand.dirs).unwrap();
        assert!(layout::collect(&stand.dirs, &lock).unwrap().is_empty());
        assert!(stand.dirs.version(&fetched.id).is_dir());
        drop(fetched);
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
        let fetched = fetch(&Memory(archive), &release, &stand.dirs, &stand.cache, &mut |_| {}).unwrap_or_else(|e| panic!("{e:?}"));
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
        let made = Package::seal(&made.dir, &made.build).unwrap();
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
        for (index, ctl) in ["#!/bin/sh\necho broken >&2\nexit 1\n", "#!/bin/sh\necho one\necho two\n", "#!/bin/sh\nexit 0\n"].into_iter().enumerate() {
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
            FetchError::Transport(Trouble::Offline("no name".into())),
            FetchError::Transport(Trouble::Refused(404)),
            FetchError::Transport(Trouble::Untrusted("certificate".into())),
            FetchError::Transport(Trouble::TooBig),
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
}
