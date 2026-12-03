//! The one owner of what is installed.
//!
//! Every installed build lives in its own directory under `<data>/<name>/versions/<id>/` that is never changed after
//! it appears. The link `current` names the build that is installed, `previous` the one to go back to; the links in
//! the user's bin folder point through `current`. Whoever changes any of this holds the `lock`.
//!
//! ```text
//! <data>/<name>/versions/<id>/   <programs>  share/…  BUILD.json
//! <data>/<name>/current  -> versions/<id>        (relative link)
//! <data>/<name>/previous -> versions/<id>        (relative link; absent = none)
//! <data>/<name>/lock                              flock'ed by whoever changes anything above
//! <data>/<name>/versions/.hold-<id>               flock'ed by the process that is installing build <id>
//! <data>/<name>/failed                            the build that closed unexpectedly on trial (JSON; absent = none)
//! <data>/<name>/pending                           the build downloaded and not yet switched to (JSON; absent = none)
//! <bin>/<binary> -> <data>/<name>/current/<binary>   (absolute links)
//! <data>/applications/…, <data>/icons/…          copies of current's share/
//! ```
//!
//!
//! `<data>/<name>/` holds other things of the program too (`mods/`, `trash/`): only `versions/`, `current`,
//! `previous`, `failed`, `pending` and `lock` are ever listed, touched or removed here.

use crate::app::App;
use rustam_build::Build;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

pub(crate) const MANIFEST: &str = "BUILD.json";
/// No `BUILD.json` is bigger than this.
const MANIFEST_LIMIT: u64 = 1 << 20;
const SCHEMA: u32 = 1;
const TEMP: &str = ".tmp-";
/// `versions/.hold-<id>`: a file whose lock says "this build is being installed by a live process".
const HOLD: &str = ".hold-";

// ---- errors ----

fn bad(path: &Path, text: impl Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{}: {text}", path.display()))
}

/// The same kind of error with the path and what was being done in front of it.
fn wrap(path: &Path, doing: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{doing} {}: {error}", path.display()))
}

/// A description that `App::check` refuses writes nothing and opens no package: every way into the install (the lock,
/// the folders from the environment, sealing and opening a package) asks this first.
fn checked(app: &App) -> io::Result<()> {
    app.check().map_err(|why| io::Error::new(io::ErrorKind::InvalidInput, why))
}

/// An id used as a path component: `[0-9A-Za-z][0-9A-Za-z._+-]*`, at most 64 bytes.
pub fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn check_id(id: &str) -> io::Result<()> {
    if valid_id(id) { return Ok(()) }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{id:?} cannot be a build id: expected 1 to 64 bytes of [0-9A-Za-z._+-] starting with a letter or digit"),
    ))
}

// ---- where ----

/// The two folders the install lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    /// The program installed here.
    pub app: &'static App,
    /// The XDG data home.
    pub data: PathBuf,
    /// The user's bin folder.
    pub bin: PathBuf,
}

impl Dirs {
    /// `$XDG_DATA_HOME` when it is an absolute path, else `$HOME/.local/share`; bin is `$XDG_BIN_HOME` when it is an
    /// absolute path, else `$HOME/.local/bin`. A data folder that is not the default one with no bin folder named is
    /// an error (`Unsupported`): a stand that gives the window its own data folder would otherwise point the user's
    /// own links at the stand's build.
    pub fn from_env(app: &'static App, lookup: &dyn Fn(&str) -> Option<OsString>) -> io::Result<Dirs> {
        checked(app)?;
        let home = lookup("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "HOME is not set to an absolute path, so the install folders cannot be found")
        })?;
        let default_data = home.join(".local/share");
        let data = lookup("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| default_data.clone());
        let bin = lookup("XDG_BIN_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        // A data folder of its own without a bin folder of its own is a stand (or a user who moved the one and not the
        // other): the links in `~/.local/bin` are then not this install's to point, and nothing here guesses.
        if bin.is_none() && data != default_data {
            return Err(io::Error::new(io::ErrorKind::Unsupported, format!(
                "XDG_DATA_HOME names {} and XDG_BIN_HOME is not set: the folder of the program links cannot be told (set XDG_BIN_HOME, or install with --prefix)", data.display())));
        }
        Ok(Dirs { app, data, bin: bin.unwrap_or_else(|| home.join(".local/bin")) })
    }

    /// `<prefix>/share` and `<prefix>/bin`: tests, `--prefix`.
    pub fn under(app: &'static App, prefix: &Path) -> Dirs { Dirs { app, data: prefix.join("share"), bin: prefix.join("bin") } }

    /// `<data>/<name>`.
    pub fn root(&self) -> PathBuf { self.data.join(self.app.name) }

    /// `<data>/<name>/versions`.
    pub fn versions(&self) -> PathBuf { self.root().join("versions") }

    /// `<data>/<name>/versions/<id>`.
    pub fn version(&self, id: &str) -> PathBuf { self.versions().join(id) }
}

/// The lock on the install: held while the file is open.
#[derive(Debug)]
pub struct Lock(File);

/// The lock is let go by saying so, not by closing the file alone: a `flock` belongs to the open file, and a program
/// this process is starting on another thread holds a copy of every descriptor between its fork and its exec — closing
/// ours would leave the lock held for that moment, and whoever asked for it next was told it is taken (two tests that
/// take a lock right after another let it go failed one run in ten, 30.11).
impl Drop for Lock {
    fn drop(&mut self) { let _ = self.0.unlock(); }
}

impl Lock {
    fn open(dirs: &Dirs) -> io::Result<File> {
        checked(dirs.app)?;
        let root = dirs.root();
        fs::create_dir_all(&root).map_err(|e| wrap(&root, "creating", e))?;
        let path = root.join("lock");
        OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path).map_err(|e| wrap(&path, "opening the lock file", e))
    }

    /// Creates the root and the lock file; waits until the lock is free.
    pub fn take(dirs: &Dirs) -> io::Result<Lock> {
        let file = Self::open(dirs)?;
        file.lock().map_err(|e| wrap(&dirs.root().join("lock"), "locking", e))?;
        Ok(Lock(file))
    }

    /// `None` when someone else holds the lock.
    pub fn try_take(dirs: &Dirs) -> io::Result<Option<Lock>> {
        let file = Self::open(dirs)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Lock(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(wrap(&dirs.root().join("lock"), "locking", e)),
        }
    }
}

// ---- files of disk ----

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn sha256_of(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path).map_err(|e| wrap(path, "reading", e))?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buffer).map_err(|e| wrap(path, "reading", e))?;
        if n == 0 { break }
        context.update(&buffer[..n]);
        size += n as u64;
    }
    Ok((size, hex(context.finish().as_ref())))
}

fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path).and_then(|d| d.sync_all()).map_err(|e| wrap(path, "syncing", e))
}

/// Writes `bytes` to `<parent>/.<leaf>.tmp-<pid>` with exactly `mode`, syncs it and renames it over `path`.
fn write_over(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let temp = beside(path, "tmp");
    let _ = fs::remove_file(&temp);
    let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&temp).map_err(|e| wrap(&temp, "creating", e))?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(mode)))
        .and_then(|()| file.sync_all())
        .map_err(|e| wrap(&temp, "writing", e));
    drop(file);
    written.and_then(|()| fs::rename(&temp, path).map_err(|e| wrap(path, "replacing", e))).inspect_err(|_| { let _ = fs::remove_file(&temp); })
}

/// `<parent>/.<leaf>.<what>-<pid>`: a name beside `path`, for what is made first and renamed over it.
fn beside(path: &Path, what: &str) -> PathBuf {
    let leaf = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{leaf}.{what}-{}", std::process::id()))
}

/// Makes `link` a symlink to `target`: a temporary link beside it, renamed over (atomic). A directory there fails.
fn point(link: &Path, target: &Path) -> io::Result<()> {
    let temp = beside(link, "link");
    let _ = fs::remove_file(&temp);
    symlink(target, &temp).map_err(|e| wrap(&temp, "linking", e))?;
    fs::rename(&temp, link).map_err(|e| {
        let _ = fs::remove_file(&temp);
        wrap(link, "replacing", e)
    })
}

// ---- the package ----

/// One file of a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative, `/`-separated.
    pub path: String,
    pub size: u64,
    /// 64 lowercase hex digits.
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    build: Build,
    files: Vec<FileEntry>,
    /// The number of the hand-over contract the build's window speaks when it is started with `--take-over` (the
    /// socket on standard input, the marks `R`, `C`, `F`): 1. Absent (0) from a build made before the hand-over
    /// existed: such a build cannot be handed the window, it is only started.
    #[serde(default)]
    hand_over: u32,
    /// The build's window, started with `--take-over` and told `RUSTAM_TAKE_OVER_SHOWN`, writes the marks `W` (its first
    /// frame) and `N` (no session can be attached). Absent (false) from a build made before them: told the variable, such
    /// a build would neither write the marks nor remove the variable, and would hand it on to every window it starts.
    #[serde(default)]
    says_shown: bool,
}

/// The hand-over contract this code writes into the packages it seals.
pub const HAND_OVER: u32 = 1;

/// A directory with the programs, files under `share/` and a `BUILD.json` that tells what is in it.
#[derive(Debug, Clone)]
pub struct Package {
    pub dir: PathBuf,
    pub build: Build,
    pub files: Vec<FileEntry>,
    /// The name of its directory under `versions/`.
    pub id: String,
}

/// Every file (relative path) and directory under `dir`, links and other non-regular things as errors that name them.
fn scan(dir: &Path, prefix: &str, files: &mut BTreeSet<String>, dirs: &mut BTreeSet<String>) -> io::Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| wrap(dir, "listing", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| wrap(dir, "listing", e))?;
        let path = entry.path();
        let name = entry.file_name().into_string().map_err(|_| bad(&path, "a name that is not text cannot be in a package"))?;
        let relative = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let meta = fs::symlink_metadata(&path).map_err(|e| wrap(&path, "reading", e))?;
        if meta.is_dir() {
            dirs.insert(relative.clone());
            scan(&path, &relative, files, dirs)?;
        } else if meta.is_file() {
            files.insert(relative);
        } else if meta.is_symlink() {
            return Err(bad(&path, "a link has no place in a package (expected a regular file)"));
        } else {
            return Err(bad(&path, "expected a regular file or a directory"));
        }
    }
    Ok(())
}

/// The directories that the listed files need, and an error naming any other one.
fn check_dirs(dir: &Path, listed: &[&str], found: &BTreeSet<String>) -> io::Result<()> {
    let mut needed = BTreeSet::new();
    for path in listed {
        let mut at = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            if !at.is_empty() { at.push('/') }
            at.push_str(part);
            needed.insert(at.clone());
        }
    }
    match found.difference(&needed).next() {
        Some(extra) => Err(bad(&dir.join(extra), "a directory with nothing listed in it has no place in a package")),
        None => Ok(()),
    }
}

fn id_of(build: &Build, files: &[FileEntry]) -> io::Result<String> {
    check_id(&build.version)?;
    // a release's id is its version: one spelled like a developer id would take that build's directory name
    if build.version.contains("-dev") { return Err(io::Error::new(io::ErrorKind::InvalidData, format!("the version {:?} is spelled like a developer build's id", build.version))) }
    let id = if build.release {
        build.version.clone()
    } else {
        let mut text = String::new();
        for file in files { text.push_str(&format!("{}  {}\n", file.sha256, file.path)) }
        let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
        format!("{}-dev.{}", build.version, &hex(digest.as_ref())[..12])
    };
    check_id(&id)?;
    Ok(id)
}

impl Package {
    /// Writes `BUILD.json` for the files that are in `dir` (used by the build tool), then opens it.
    pub fn seal(app: &App, dir: &Path, build: &Build) -> io::Result<Package> {
        checked(app)?;
        let (mut found, mut found_dirs) = (BTreeSet::new(), BTreeSet::new());
        scan(dir, "", &mut found, &mut found_dirs)?;
        found.remove(MANIFEST);
        let mut files = Vec::new();
        for path in &found {
            if !app.path_ok(path) {
                return Err(bad(&dir.join(path), format!("not a part of a package ({})", app.may_hold.0)));
            }
            let (size, sha256) = sha256_of(&dir.join(path))?;
            files.push(FileEntry { path: path.clone(), size, sha256 });
        }
        for &name in app.binaries {
            if !found.contains(name) { return Err(bad(&dir.join(name), "the program is missing from the package")) }
        }
        check_dirs(dir, &found.iter().map(String::as_str).collect::<Vec<_>>(), &found_dirs)?;
        id_of(build, &files)?;
        let mut text = serde_json::to_string_pretty(&Manifest { schema: SCHEMA, build: build.clone(), files, hand_over: HAND_OVER, says_shown: true }).map_err(io::Error::other)?;
        text.push('\n');
        write_over(&dir.join(MANIFEST), text.as_bytes(), 0o644)?;
        Package::open(app, dir)
    }

    /// Reads `BUILD.json` and checks the directory against it: every listed file is a regular file of that size and
    /// hash, all programs are listed, nothing else is in the directory, the schema is 1.
    pub fn open(app: &App, dir: &Path) -> io::Result<Package> {
        checked(app)?;
        let manifest_path = dir.join(MANIFEST);
        let manifest = Self::read_manifest(&manifest_path)?;
        let mut previous: Option<&str> = None;
        for file in &manifest.files {
            if !app.path_ok(&file.path) {
                return Err(bad(&manifest_path, format!("the path {:?} is not allowed ({})", file.path, app.may_hold.1)));
            }
            if previous.is_some_and(|p| p >= file.path.as_str()) {
                return Err(bad(&manifest_path, format!("the files are not sorted by path, or {:?} is listed twice", file.path)));
            }
            previous = Some(&file.path);
            if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(bad(&manifest_path, format!("the hash of {:?} is not 64 lowercase hex digits", file.path)));
            }
        }
        let listed: BTreeSet<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
        for &name in app.binaries {
            if !listed.contains(name) { return Err(bad(&manifest_path, format!("the program {name:?} is not listed"))) }
        }
        let (mut found, mut found_dirs) = (BTreeSet::new(), BTreeSet::new());
        scan(dir, "", &mut found, &mut found_dirs)?;
        found.remove(MANIFEST);
        if let Some(extra) = found.iter().find(|f| !listed.contains(f.as_str())) {
            return Err(bad(&dir.join(extra), "a file that BUILD.json does not list"));
        }
        check_dirs(dir, &listed.iter().copied().collect::<Vec<_>>(), &found_dirs)?;
        for file in &manifest.files {
            let path = dir.join(&file.path);
            if !found.contains(&file.path) { return Err(bad(&path, "listed in BUILD.json but missing")) }
            let (size, sha256) = sha256_of(&path)?;
            if size != file.size { return Err(bad(&path, format!("expected {} bytes as BUILD.json says, found {size}", file.size))) }
            if sha256 != file.sha256 { return Err(bad(&path, format!("expected sha256 {} as BUILD.json says, found {sha256}", file.sha256))) }
        }
        let id = id_of(&manifest.build, &manifest.files).map_err(|e| bad(&manifest_path, e))?;
        Ok(Package { dir: dir.to_path_buf(), build: manifest.build, files: manifest.files, id })
    }

    fn read_manifest(path: &Path) -> io::Result<Manifest> {
        let meta = fs::symlink_metadata(path).map_err(|e| wrap(path, "reading", e))?;
        if !meta.is_file() { return Err(bad(path, "expected a regular file")) }
        // the list of a few dozen files; a file far bigger than that is not one
        if meta.len() > MANIFEST_LIMIT { return Err(bad(path, format!("expected at most {MANIFEST_LIMIT} bytes, found {}", meta.len()))) }
        let text = fs::read(path).map_err(|e| wrap(path, "reading", e))?;
        let manifest: Manifest = serde_json::from_slice(&text).map_err(|e| bad(path, format!("not a valid BUILD.json: {e}")))?;
        if manifest.schema != SCHEMA { return Err(bad(path, format!("expected schema {SCHEMA}, found {}", manifest.schema))) }
        Ok(manifest)
    }
}

// ---- the folder of builds ----

/// What `add` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    pub id: String,
    pub dir: PathBuf,
    /// False: the same package was already there and nothing was written.
    pub fresh: bool,
}

fn copy_file(from: &Path, to: &Path, mode: u32) -> io::Result<()> {
    let mut source = File::open(from).map_err(|e| wrap(from, "reading", e))?;
    let mut target = OpenOptions::new().write(true).create_new(true).mode(mode).open(to).map_err(|e| wrap(to, "creating", e))?;
    io::copy(&mut source, &mut target).map_err(|e| wrap(to, "writing", e))?;
    target.set_permissions(fs::Permissions::from_mode(mode)).map_err(|e| wrap(to, "setting the mode of", e))?;
    target.sync_all().map_err(|e| wrap(to, "syncing", e))
}

fn make_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o755).create(path).map_err(|e| wrap(path, "creating", e))
}

/// Copies the package into `tmp`, directories and files synced; checks the copy against the package's list.
fn copy_package(dirs: &Dirs, package: &Package, tmp: &Path) -> io::Result<()> {
    make_dir(tmp)?;
    let mut made_dirs = BTreeSet::new();
    for file in &package.files {
        let relative = Path::new(&file.path);
        if let Some(parent) = relative.parent().filter(|p| !p.as_os_str().is_empty()) {
            let mut at = PathBuf::new();
            for part in parent.components() {
                at.push(part);
                if made_dirs.insert(at.clone()) { make_dir(&tmp.join(&at))? }
            }
        }
        copy_file(&package.dir.join(relative), &tmp.join(relative), dirs.app.mode_of(&file.path))?;
    }
    copy_file(&package.dir.join(MANIFEST), &tmp.join(MANIFEST), 0o644)?;
    // the copy is checked, so a source that changed while it was read cannot be installed
    let copy = Package::open(dirs.app, tmp)?;
    if copy.files != package.files { return Err(bad(&package.dir, "changed while it was being copied")) }
    for dir in made_dirs.iter().rev() { sync_dir(&tmp.join(dir))? }
    sync_dir(tmp)
}

/// Makes `versions/<id>` hold the package. Already there and equal: `fresh: false`, nothing written. There but
/// different: an error that names the directory, nothing changed.
pub fn add(dirs: &Dirs, _lock: &Lock, package: &Package) -> io::Result<Added> {
    check_id(&package.id)?;
    let versions = dirs.versions();
    fs::create_dir_all(&versions).map_err(|e| wrap(&versions, "creating", e))?;
    let target = dirs.version(&package.id);
    if fs::symlink_metadata(&target).is_ok() {
        return match Package::open(dirs.app, &target) {
            Ok(there) if there.files == package.files => Ok(Added { id: package.id.clone(), dir: target, fresh: false }),
            Ok(_) => Err(bad(&target, format!("another build is already installed under the id {}", package.id))),
            Err(e) => Err(bad(&target, format!("something that is not an intact copy of this build is already under the id {} ({e})", package.id))),
        };
    }
    let tmp = versions.join(format!("{TEMP}{}-{}", package.id, std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    if let Err(e) = copy_package(dirs, package, &tmp) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_dir_all(&tmp);
        wrap(&target, "renaming into place", e)
    })?;
    sync_dir(&versions)?;
    Ok(Added { id: package.id.clone(), dir: target, fresh: true })
}

/// The claim of a process on a build it has added and that is not yet current: the open `versions/.hold-<id>` with an
/// exclusive lock on it. The kernel is the owner of "this build is being installed": dropping the `Hold`, or the death
/// of the process, lets the lock go, and `collect` keeps every build whose hold file is locked by someone.
#[derive(Debug)]
pub struct Hold {
    file: File,
    path: PathBuf,
}

impl Hold {
    /// Removes the hold file while the lock is still held and then lets it go. Only under the layout lock (so nobody
    /// can be taking a hold of the same build in between): for a build that was discarded.
    pub fn forget(self, _lock: &Lock) -> io::Result<()> {
        fs::remove_file(&self.path).map_err(|e| wrap(&self.path, "removing", e))
    }
}

/// Let go by saying so, as [`Lock`] is and for the same reason.
impl Drop for Hold {
    fn drop(&mut self) { let _ = self.file.unlock(); }
}

/// Takes the hold of build `id` (the file is made when missing). Call it under the layout lock and before `add`.
/// An error of kind `WouldBlock` when another process (or another hold of this process) already holds that build.
pub fn hold(dirs: &Dirs, _lock: &Lock, id: &str) -> io::Result<Hold> {
    check_id(id)?;
    let versions = dirs.versions();
    fs::create_dir_all(&versions).map_err(|e| wrap(&versions, "creating", e))?;
    let path = versions.join(format!("{HOLD}{id}"));
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path).map_err(|e| wrap(&path, "opening the hold file", e))?;
    match file.try_lock() {
        Ok(()) => Ok(Hold { file, path }),
        Err(fs::TryLockError::WouldBlock) => Err(io::Error::new(io::ErrorKind::WouldBlock, format!("another install of build {id} is under way ({})", path.display()))),
        Err(fs::TryLockError::Error(e)) => Err(wrap(&path, "locking", e)),
    }
}

/// The ids whose hold is taken by somebody; a hold file nobody holds is a leftover and is removed here. Under the
/// layout lock, so a hold cannot be taken between the try and the removal.
fn held_ids(versions: &Path) -> io::Result<BTreeSet<String>> {
    let mut held = BTreeSet::new();
    let entries = match fs::read_dir(versions) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(held),
        Err(e) => return Err(wrap(versions, "listing", e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| wrap(versions, "listing", e))?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_prefix(HOLD)) else { continue };
        let path = entry.path();
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(wrap(&path, "opening the hold file", e)),
        };
        match file.try_lock() {
            Ok(()) => { fs::remove_file(&path).map_err(|e| wrap(&path, "removing", e))?; let _ = file.unlock(); }
            Err(fs::TryLockError::WouldBlock) => { held.insert(id.to_string()); }
            Err(fs::TryLockError::Error(e)) => return Err(wrap(&path, "locking", e)),
        }
    }
    Ok(held)
}

/// The id a link of the root names, when it is the relative link `versions/<id>` to an existing directory.
fn link_id(dirs: &Dirs, name: &str) -> Option<String> {
    let target = fs::read_link(dirs.root().join(name)).ok()?;
    let mut parts = target.components();
    let (Some(Component::Normal(first)), Some(Component::Normal(id)), None) = (parts.next(), parts.next(), parts.next()) else { return None };
    let id = id.to_str()?;
    if first != "versions" || !valid_id(id) { return None }
    fs::symlink_metadata(dirs.version(id)).ok()?.is_dir().then(|| id.to_string())
}

/// The id `current` names.
pub fn current(dirs: &Dirs) -> Option<String> { link_id(dirs, "current") }

/// The build recorded in `versions/<id>/BUILD.json`; `None` when `id` is not an id or the file does not read.
pub fn build_of(dirs: &Dirs, id: &str) -> Option<Build> {
    if !valid_id(id) { return None }
    Package::read_manifest(&dirs.version(id).join(MANIFEST)).ok().map(|manifest| manifest.build)
}

/// Whether the window of build `id` can be handed the window (`rustam --take-over`): its `BUILD.json` names a hand-over
/// contract this code speaks. A build sealed before the hand-over existed says none; started with `--take-over` it
/// would open as an ordinary launch, wait for the name for ever and be stopped at the deadline (seen on the stand,
/// 30.11: 35 s with no window when going back to such a build).
pub fn takes_over(dirs: &Dirs, id: &str) -> bool {
    valid_id(id) && Package::read_manifest(&dirs.version(id).join(MANIFEST)).is_ok_and(|manifest| manifest.hand_over == HAND_OVER)
}

/// Whether the window of build `id`, taking the window over, is to be told that its old window reads `W` and `N`
/// (`RUSTAM_TAKE_OVER_SHOWN`): only when its `BUILD.json` says the build writes them and removes the variable at its start.
/// The version is not asked: a build says what it can.
pub fn says_shown(dirs: &Dirs, id: &str) -> bool {
    valid_id(id) && Package::read_manifest(&dirs.version(id).join(MANIFEST)).is_ok_and(|manifest| manifest.hand_over == HAND_OVER && manifest.says_shown)
}

/// Whether the window of build `id` can be started on a way back (`--take-over` with the failed build named, by the guard
/// of a build on trial): every build that takes the window over, and the release 0.2.0. That release speaks the hand-over
/// (its way back says `R` at its first frame and makes itself current once it has the name, as 0.2.1 and 0.3.0 do), but
/// it was sealed before `BUILD.json` said so; without this a build installed over 0.2.0 had no guard at all.
pub fn comes_back(dirs: &Dirs, id: &str) -> bool {
    takes_over(dirs, id) || build_of(dirs, id).is_some_and(|build| build.release && build.version == "0.2.0")
}

/// The id `previous` names, when its directory exists and it is not the current one.
pub fn previous(dirs: &Dirs) -> Option<String> { link_id(dirs, "previous").filter(|id| current(dirs).as_ref() != Some(id)) }

/// What `switch` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    /// The build that was current before, when it changed.
    pub from: Option<String>,
    pub changed: bool,
}

/// Makes `id` current; the old current becomes `previous` first. Switching to the previous build is this same call.
pub fn switch(dirs: &Dirs, lock: &Lock, id: &str) -> io::Result<Switched> {
    check_id(id)?;
    let dir = dirs.version(id);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{}: build {id} is not installed (expected a directory)", dir.display())));
    }
    // A switch to any build ends the wait of a downloaded one: it is that build now, or the user chose another.
    clear_pending(dirs, lock, None)?;
    let from = current(dirs);
    if from.as_deref() == Some(id) { return Ok(Switched { from: None, changed: false }) }
    let root = dirs.root();
    if let Some(old) = &from { point(&root.join("previous"), &Path::new("versions").join(old))? }
    point(&root.join("current"), &Path::new("versions").join(id))?;
    sync_dir(&root)?;
    Ok(Switched { from, changed: true })
}

/// Takes back a `switch` to `failed`, a build that did not come up: when `current` names it, `current` goes back to
/// what `previous` names and the `previous` link is removed (a build that did not start is never the one to go back
/// to). Returns whether anything changed; `current` naming something else is `Ok(false)`. `current` naming `failed`
/// with no previous build to return to is an error that says so.
pub fn undo_switch(dirs: &Dirs, _lock: &Lock, failed: &str) -> io::Result<bool> {
    check_id(failed)?;
    if current(dirs).as_deref() != Some(failed) { return Ok(false) }
    let Some(back) = previous(dirs) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("build {failed} is the installed one and there is no previous build to return to")));
    };
    let root = dirs.root();
    point(&root.join("current"), &Path::new("versions").join(&back))?;
    let previous_link = root.join("previous");
    fs::remove_file(&previous_link).map_err(|e| wrap(&previous_link, "removing", e))?;
    sync_dir(&root)?;
    Ok(true)
}

/// `<root>/failed`: the last build whose window closed unexpectedly while it was on trial (it had made itself current
/// and nobody had used it yet), written by the guard that took it back (`rustam --guard`). The window reads it to mark
/// that version in its menu instead of offering it as a plain update; the guard of a build that is confirmed removes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub id: String,
    pub version: String,
    pub release: bool,
}

const FAILED: &str = "failed";

/// The build the record names, when the record reads.
pub fn failed(dirs: &Dirs) -> Option<Failed> {
    let path = dirs.root().join(FAILED);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MANIFEST_LIMIT) { return None }
    serde_json::from_slice(&fs::read(&path).ok()?).ok()
}

/// Records `id` as the build that closed unexpectedly on trial (its `BUILD.json` gives the version; one that does not
/// read is recorded by its id alone).
pub fn mark_failed(dirs: &Dirs, lock: &Lock, id: &str) -> io::Result<()> {
    check_id(id)?;
    let build = build_of(dirs, id);
    let record = Failed { id: id.to_owned(), version: build.as_ref().map_or_else(|| id.to_owned(), |b| b.version.clone()), release: build.is_some_and(|b| b.release) };
    let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
    write_over(&dirs.root().join(FAILED), &bytes, 0o644)?;
    sync_dir(&dirs.root())?;
    // a build that failed is never started again by itself
    clear_pending(dirs, lock, Some(id)).map(|_| ())
}

/// Removes the record: a build was confirmed after the failure, the same build or another one (an install that proved
/// itself ends what the record said); returns whether there was one.
pub fn clear_failed(dirs: &Dirs, _lock: &Lock) -> io::Result<bool> {
    let path = dirs.root().join(FAILED);
    if fs::symlink_metadata(&path).is_err() { return Ok(false) }
    fs::remove_file(&path).map_err(|e| wrap(&path, "removing", e))?;
    Ok(true)
}

/// `<root>/pending`: the build that was downloaded, checked and added to the install and that nobody has switched to yet
/// (the window that downloaded it ended without restarting on it). Written by whoever finished the download
/// (`fetch::fetch`), read by a plain start of the current build, which hands its window over to that build. The same form
/// as [`Failed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub id: String,
    pub version: String,
    pub release: bool,
}

const PENDING: &str = "pending";

/// The build the record names, when the record reads.
pub fn pending(dirs: &Dirs) -> Option<Pending> {
    let path = dirs.root().join(PENDING);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MANIFEST_LIMIT) { return None }
    serde_json::from_slice(&fs::read(&path).ok()?).ok()
}

/// Records `id`, a build under `versions/`, as the one that waits to be started.
pub fn mark_pending(dirs: &Dirs, _lock: &Lock, id: &str) -> io::Result<()> {
    check_id(id)?;
    let build = build_of(dirs, id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{}: build {id} is not installed", dirs.version(id).display())))?;
    let record = Pending { id: id.to_owned(), version: build.version, release: build.release };
    let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
    write_over(&dirs.root().join(PENDING), &bytes, 0o644)?;
    sync_dir(&dirs.root())
}

/// Removes the record. `only`: when it names that build (a build that failed, a build that was confirmed); none: whatever
/// it names (a switch to any build ends the wait). Idempotent; returns whether a record was removed.
pub fn clear_pending(dirs: &Dirs, _lock: &Lock, only: Option<&str>) -> io::Result<bool> {
    let path = dirs.root().join(PENDING);
    if fs::symlink_metadata(&path).is_err() { return Ok(false) }
    // A record that does not read names nothing and goes as well.
    if let (Some(only), Some(record)) = (only, pending(dirs)) && record.id != only { return Ok(false) }
    fs::remove_file(&path).map_err(|e| wrap(&path, "removing", e))?;
    sync_dir(&dirs.root())?;
    Ok(true)
}

/// The build a plain start of build `own` goes over to: the one the record names, when `own` is the current build. A
/// record whose build is not there, is not whole (`Package::open`), cannot take the window over, has failed, is the
/// current build itself or is not newer than it (`Build::age`: a downloaded build is always newer when it is recorded,
/// and a start never goes back by itself) is removed, and the start is a plain one. Under the lock.
pub fn take_pending(dirs: &Dirs, lock: &Lock, own: &str) -> io::Result<Option<String>> {
    let Some(record) = pending(dirs) else {
        // nothing, or a record that does not read
        clear_pending(dirs, lock, None)?;
        return Ok(None);
    };
    let current = current(dirs);
    if current.as_deref() != Some(own) { return Ok(None) }
    let whole = || Package::open(dirs.app, &dirs.version(&record.id)).is_ok_and(|package| package.id == record.id);
    let failed = failed(dirs).is_some_and(|failed| failed.id == record.id);
    let newer = || match (build_of(dirs, &record.id), build_of(dirs, own)) {
        (Some(waiting), Some(running)) => waiting.age(&running) == Some(std::cmp::Ordering::Greater),
        // what cannot be read cannot be told newer
        _ => false,
    };
    if !valid_id(&record.id) || current.as_deref() == Some(record.id.as_str()) || failed || !takes_over(dirs, &record.id) || !whole() || !newer() {
        clear_pending(dirs, lock, None)?;
        return Ok(None);
    }
    Ok(Some(record.id))
}

// ---- making the rest true ----

/// One thing `make_true` looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub path: PathBuf,
    pub changed: bool,
}

fn remove_any(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| wrap(path, "reading", e))?;
    (if meta.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }).map_err(|e| wrap(path, "removing", e))
}

/// What `beside(path, what)` makes, of any process: `.<leaf>.<what>-<pid>` in the folder of `path`.
fn made_beside(path: &Path, what: &str) -> io::Result<Vec<PathBuf>> {
    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) else { return Ok(Vec::new()) };
    let prefix = format!(".{}.{what}-", leaf.to_string_lossy());
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(wrap(parent, "listing", e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| wrap(parent, "listing", e))?;
        let name = entry.file_name();
        let pid = name.to_str().and_then(|name| name.strip_prefix(prefix.as_str()));
        if pid.is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())) && !entry.file_type().is_ok_and(|t| t.is_dir()) {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// The files under `share/` that a build under `versions/` other than `current` lists and `package` (the current one) does
/// not: the copies that were placed for that build. Only paths this program's package may hold.
fn stale_shares(dirs: &Dirs, current: &str, package: &Package) -> io::Result<BTreeSet<String>> {
    let listed: BTreeSet<&str> = package.files.iter().map(|f| f.path.as_str()).collect();
    let versions = dirs.versions();
    let mut stale = BTreeSet::new();
    for entry in fs::read_dir(&versions).map_err(|e| wrap(&versions, "listing", e))? {
        let entry = entry.map_err(|e| wrap(&versions, "listing", e))?;
        let Some(id) = entry.file_name().to_str().filter(|id| valid_id(id) && *id != current).map(str::to_owned) else { continue };
        let Ok(manifest) = Package::read_manifest(&dirs.version(&id).join(MANIFEST)) else { continue };
        for file in manifest.files {
            if file.path.starts_with("share/") && !listed.contains(file.path.as_str()) && dirs.app.path_ok(&file.path) { stale.insert(file.path); }
        }
    }
    Ok(stale)
}

/// Makes everything outside `versions/` true again for the current build; idempotent.
pub fn make_true(dirs: &Dirs, _lock: &Lock) -> io::Result<Vec<Step>> {
    let root = dirs.root();
    let current_id = current(dirs).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{}: no build is current (expected a link to versions/<id>)", root.join("current").display())))?;
    let package = Package::open(dirs.app, &dirs.version(&current_id))?;
    // nothing is changed when a program's place is a directory
    for &name in dirs.app.binaries {
        let link = dirs.bin.join(name);
        if fs::symlink_metadata(&link).is_ok_and(|m| m.is_dir()) {
            return Err(bad(&link, "expected a link, a file or nothing, found a directory"));
        }
    }
    let mut steps = Vec::new();
    // (1) half-made leftovers
    let versions = dirs.versions();
    let mut leftovers = Vec::new();
    for entry in fs::read_dir(&versions).map_err(|e| wrap(&versions, "listing", e))? {
        let entry = entry.map_err(|e| wrap(&versions, "listing", e))?;
        if entry.file_name().to_string_lossy().starts_with(TEMP) { leftovers.push(entry.path()) }
    }
    leftovers.sort();
    // and the names a link or a copy is made under before it is renamed into place (`beside`), left by a process that
    // ended in between (a power cut): under the lock nobody is making one, so each of them is a leftover
    let root_files = [("current", "link"), ("previous", "link"), (FAILED, "tmp"), (PENDING, "tmp")].map(|(name, what)| (root.join(name), what));
    let bin_links = dirs.app.binaries.iter().map(|name| (dirs.bin.join(name), "link"));
    let share_copies = package.files.iter().filter(|f| f.path.starts_with("share/")).map(|f| (dirs.data.join(&f.path["share/".len()..]), "tmp"));
    for (path, what) in root_files.into_iter().chain(bin_links).chain(share_copies) { leftovers.extend(made_beside(&path, what)?) }
    for path in leftovers {
        remove_any(&path)?;
        steps.push(Step { path, changed: true });
    }
    // (2) the links in bin
    fs::create_dir_all(&dirs.bin).map_err(|e| wrap(&dirs.bin, "creating", e))?;
    for &name in dirs.app.binaries {
        let link = dirs.bin.join(name);
        let want = root.join("current").join(name);
        let changed = fs::read_link(&link).ok().as_deref() != Some(want.as_path());
        if changed { point(&link, &want)? }
        steps.push(Step { path: link, changed });
    }
    if steps.iter().any(|step| step.changed) { sync_dir(&dirs.bin)? }
    // (3) the copies of share/
    let bin_text = dirs.bin.to_string_lossy().into_owned();
    for file in package.files.iter().filter(|f| f.path.starts_with("share/")) {
        let source = package.dir.join(&file.path);
        let dest = dirs.data.join(&file.path["share/".len()..]);
        let mut bytes = fs::read(&source).map_err(|e| wrap(&source, "reading", e))?;
        if file.path.ends_with(".desktop") {
            let text = String::from_utf8(bytes).map_err(|_| bad(&source, "a desktop entry that is not UTF-8 text"))?;
            bytes = text.replace("@BIN@", &bin_text).into_bytes();
        }
        let same = fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file() && m.mode() & 0o7777 == 0o644) && fs::read(&dest).is_ok_and(|b| b == bytes);
        if !same {
            if let Some(parent) = dest.parent() { fs::create_dir_all(parent).map_err(|e| wrap(parent, "creating", e))? }
            write_over(&dest, &bytes, 0o644)?;
        }
        steps.push(Step { path: dest, changed: !same });
    }
    // (3b) the copies of share/ that another installed build has and the current one does not (an icon of a size it no
    // longer ships): they were placed for that build, and nothing else removes them
    for path in stale_shares(dirs, &current_id, &package)? {
        let dest = dirs.data.join(&path["share/".len()..]);
        let mut gone = made_beside(&dest, "tmp")?;
        if fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file()) { gone.push(dest) }
        for path in gone {
            fs::remove_file(&path).map_err(|e| wrap(&path, "removing", e))?;
            steps.push(Step { path, changed: true });
        }
    }
    // (4) a previous that is no use
    let previous_link = root.join("previous");
    let exists = fs::symlink_metadata(&previous_link).is_ok();
    let useless = exists && previous(dirs).is_none();
    if useless { remove_any(&previous_link)? }
    if exists { steps.push(Step { path: previous_link, changed: useless }) }
    Ok(steps)
}

// ---- who runs what ----

/// The permitted capabilities of a process (`CapPrm` of its `status`).
fn permitted_caps(process: &Path) -> io::Result<u64> {
    let text = fs::read_to_string(process.join("status"))?;
    text.lines()
        .find_map(|line| line.strip_prefix("CapPrm:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no CapPrm line"))
}

/// The process has a permitted capability that `ours` lacks, which is what makes the kernel refuse to show its `exe`.
fn holds_more(process: &Path, ours: u64) -> bool { permitted_caps(process).is_ok_and(|theirs| theirs & !ours != 0) }

/// The ids under `versions/` that a running process uses (its `/proc/<pid>/exe` lies under `versions/<id>/`).
/// A process of another user whose `exe` cannot be read is skipped; one of ours that cannot be read is an error,
/// because then the answer is unknown.
pub fn in_use(dirs: &Dirs) -> io::Result<BTreeSet<String>> {
    let mut used = BTreeSet::new();
    let versions = match fs::canonicalize(dirs.versions()) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(used),
        Err(e) => return Err(wrap(&dirs.versions(), "resolving", e)),
    };
    let proc = Path::new("/proc");
    let ours = fs::metadata("/proc/self").map_err(|e| wrap(Path::new("/proc/self"), "reading", e))?.uid();
    let our_caps = permitted_caps(Path::new("/proc/self")).map_err(|e| wrap(Path::new("/proc/self/status"), "reading", e))?;
    for entry in fs::read_dir(proc).map_err(|e| wrap(proc, "listing", e))? {
        let entry = entry.map_err(|e| wrap(proc, "listing", e))?;
        let name = entry.file_name();
        let Some(pid) = name.to_str().filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) else { continue };
        let dir = proc.join(pid);
        let target = match fs::read_link(dir.join("exe")) {
            Ok(target) => target,
            // gone meanwhile, or a kernel thread (a pid with no exe)
            Err(e) if e.kind() == io::ErrorKind::NotFound || !dir.exists() => continue,
            // the kernel gives the files of a process that is not dumpable (set-uid, `(sd-pam)`) to root, so `exe`
            // not being the user's means the process is not one the user started from an installed build
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => match fs::symlink_metadata(dir.join("exe")) {
                Ok(m) if m.uid() != ours => continue,
                Err(g) if g.kind() == io::ErrorKind::NotFound => continue,
                // the kernel refuses `exe` of a process that holds capabilities we do not (the user's own
                // `systemd --user` does); none of our programs is installed with any, so it is not one of them
                _ if holds_more(&dir, our_caps) => continue,
                _ => return Err(wrap(&dir.join("exe"), "reading (a process of this user, so \"who runs which build\" is unknown)", e)),
            },
            Err(e) => return Err(wrap(&dir.join("exe"), "reading", e)),
        };
        let text = target.to_string_lossy();
        let target = Path::new(text.strip_suffix(" (deleted)").unwrap_or(&text));
        let Ok(rest) = target.strip_prefix(&versions) else { continue };
        let mut parts = rest.components();
        if let (Some(Component::Normal(id)), Some(_)) = (parts.next(), parts.next())
            && let Some(id) = id.to_str().filter(|id| valid_id(id))
        {
            used.insert(id.to_string());
        }
    }
    Ok(used)
}

/// Removes every build that is not current, not previous, not in use and not held (`hold`); returns the removed ids. When `in_use`
/// fails nothing is removed. A directory is first renamed to `.tmp-rm-<id>-<pid>` so a half-deleted build never looks
/// installed.
pub fn collect(dirs: &Dirs, lock: &Lock) -> io::Result<Vec<String>> {
    let used = in_use(dirs)?;
    let versions = dirs.versions();
    let held = held_ids(&versions)?;
    // The build that waits to be started is kept for the start that goes over to it.
    let waiting = pending(dirs).map(|record| record.id);
    let keep: BTreeSet<String> = [link_id(dirs, "current"), link_id(dirs, "previous"), waiting.clone()].into_iter().flatten().chain(used).chain(held).collect();
    let entries = match fs::read_dir(&versions) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(wrap(&versions, "listing", e)),
    };
    let mut doomed = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|e| wrap(&versions, "listing", e))?;
        let Some(id) = entry.file_name().to_str().filter(|n| valid_id(n)).map(str::to_string) else { continue };
        if keep.contains(&id) || !entry.file_type().is_ok_and(|t| t.is_dir()) { continue }
        doomed.insert(id, entry.path());
    }
    let mut removed = Vec::new();
    for (id, path) in doomed {
        take_away(&versions, &id, &path)?;
        removed.push(id);
    }
    if !removed.is_empty() { sync_dir(&versions)? }
    // The record of a developer build whose folder is gone names nothing that can come again. A release's record stays:
    // the way back itself removes the failed build's folder (its commit collects), and the same release can be
    // downloaded again under the same id.
    if failed(dirs).is_some_and(|record| !record.release && removed.contains(&record.id)) {
        let path = dirs.root().join(FAILED);
        fs::remove_file(&path).map_err(|e| wrap(&path, "removing", e))?;
    }
    // A record of a waiting build whose folder is gone names nothing to start.
    if let Some(id) = waiting && !fs::symlink_metadata(dirs.version(&id)).is_ok_and(|m| m.is_dir()) { clear_pending(dirs, lock, Some(&id))?; }
    Ok(removed)
}

/// Renames the build directory `path` to `.tmp-rm-<id>-<pid>` and removes it, so a half-deleted build never looks
/// installed.
fn take_away(versions: &Path, id: &str, path: &Path) -> io::Result<()> {
    let gone = versions.join(format!("{TEMP}rm-{id}-{}", std::process::id()));
    fs::rename(path, &gone).map_err(|e| wrap(path, "renaming away", e))?;
    fs::remove_dir_all(&gone).map_err(|e| wrap(&gone, "removing", e))
}

/// Takes back a build that `add` has just made (`fresh: true`) and that turned out not to run. Not for a build that
/// anything may be using: `collect` is the way to remove those.
pub(crate) fn discard(dirs: &Dirs, _lock: &Lock, id: &str) -> io::Result<()> {
    check_id(id)?;
    let versions = dirs.versions();
    take_away(&versions, id, &dirs.version(id))?;
    sync_dir(&versions)
}

/// Where a program runs from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// From `versions/<id>/` of the install.
    Managed { id: String, release: bool },
    Outside,
}

/// `Managed` when the canonical path of `exe` is `<canonical versions>/<id>/<one of app.binaries>` and that directory's
/// `BUILD.json` reads; else `Outside`.
pub fn origin(dirs: &Dirs, exe: &Path) -> Origin {
    let (Ok(exe), Ok(versions)) = (fs::canonicalize(exe), fs::canonicalize(dirs.versions())) else { return Origin::Outside };
    let Ok(rest) = exe.strip_prefix(&versions) else { return Origin::Outside };
    let mut parts = rest.components();
    let (Some(Component::Normal(id)), Some(Component::Normal(leaf)), None) = (parts.next(), parts.next(), parts.next()) else { return Origin::Outside };
    let Some(id) = id.to_str().filter(|id| valid_id(id)) else { return Origin::Outside };
    if !leaf.to_str().is_some_and(|l| dirs.app.binaries.contains(&l)) { return Origin::Outside }
    match Package::read_manifest(&versions.join(id).join(MANIFEST)) {
        Ok(manifest) => Origin::Managed { id: id.to_string(), release: manifest.build.release },
        Err(_) => Origin::Outside,
    }
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
