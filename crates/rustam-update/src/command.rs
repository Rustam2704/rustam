//! Shared install, update, and go-back steps. Callers decide how to tell the user and start their program.

use crate::app::App;
use crate::feed::{Check, Release, Transport, Why};
use crate::fetch::{self, FetchError, Fetched, Stage, UpdateLock};
use crate::layout::{self, Dirs, Hold, Lock, Origin, Package, Step};
use std::io;
use std::path::{Path, PathBuf};

/// A package that was put under `versions/`: held until the caller has made it current or given it up.
pub struct Placed {
    pub id: String,
    pub label: String,
    pub dir: PathBuf,
    pub fresh: bool,
    pub hold: Hold,
}

/// Opens the package in `dir`, takes its hold and adds it. Under the layout lock.
pub fn place(dirs: &Dirs, lock: &Lock, dir: &Path) -> io::Result<Placed> {
    let package = Package::open(dirs.app, dir)?;
    let hold = layout::hold(dirs, lock, &package.id)?;
    let added = layout::add(dirs, lock, &package)?;
    Ok(Placed { id: package.id, label: package.build.label(), dir: added.dir, fresh: added.fresh, hold })
}

/// What making a build the installed one did.
pub struct Current {
    pub from: Option<String>,
    pub changed: bool,
    pub steps: Vec<Step>,
    pub removed: Vec<String>,
    /// `collect` failed: the switch is done, the builds nothing uses were not removed (the reason).
    pub not_collected: Option<String>,
}

/// `switch`, `make_true`, `collect`, in that order, under the layout lock. A failing `collect` is not an error.
pub fn make_current(dirs: &Dirs, lock: &Lock, id: &str) -> io::Result<Current> {
    let switched = layout::switch(dirs, lock, id)?;
    let steps = layout::make_true(dirs, lock)?;
    let (removed, not_collected) = match layout::collect(dirs, lock) {
        Ok(removed) => (removed, None),
        Err(why) => (Vec::new(), Some(why.to_string())),
    };
    Ok(Current { from: switched.from, changed: switched.changed, steps, removed, not_collected })
}

/// Why a build does not update itself.
#[derive(Debug, PartialEq, Eq)]
pub enum NotHere { Developer, Outside }

/// A build updates itself only when it runs from `versions/` and is a release, or a developer build of a program whose
/// developer builds update (`App::developer_builds_update`).
pub fn updates_itself(app: &App, origin: &Origin) -> Result<(), NotHere> {
    match origin {
        Origin::Managed { release: true, .. } => Ok(()),
        Origin::Managed { release: false, .. } if app.developer_builds_update => Ok(()),
        Origin::Managed { release: false, .. } => Err(NotHere::Developer),
        Origin::Outside => Err(NotHere::Outside),
    }
}

/// What looking for a newer build came to. Nothing is switched: the caller makes `Fetched.id` the running build its
/// own way while it keeps `Fetched.hold`.
#[allow(clippy::large_enum_variant)]
pub enum Newer {
    NotHere(NotHere),
    /// Another update holds the update lock.
    Busy,
    /// The update lock could not be taken (the reason).
    NoLock(String),
    UpToDate,
    NoBuildForThisPlatform { version: String },
    CheckFailed(Why),
    FetchFailed(FetchError),
    Fetched { release: Release, fetched: Fetched, one: UpdateLock },
}

/// Guard, take the update lock, check, then fetch. `available` is called once before the download starts.
pub fn newer(
    dirs: &Dirs,
    cache: &Path,
    origin: &Origin,
    check: &dyn Fn() -> Check,
    transport: &dyn Transport,
    available: &mut dyn FnMut(&Release),
    progress: &mut dyn FnMut(Stage),
) -> Newer {
    if let Err(why) = updates_itself(dirs.app, origin) { return Newer::NotHere(why) }
    let one = match UpdateLock::try_take(cache) {
        Ok(Some(one)) => one,
        Ok(None) => return Newer::Busy,
        Err(why) => return Newer::NoLock(why.to_string()),
    };
    match check() {
        Check::UpToDate { .. } => Newer::UpToDate,
        Check::NoBuildForThisPlatform { version } => Newer::NoBuildForThisPlatform { version },
        Check::Failed(why) => Newer::CheckFailed(why),
        Check::Available(release) => {
            available(&release);
            match fetch::fetch(transport, &release, dirs, cache, &one, progress) {
                Ok(fetched) => Newer::Fetched { release, fetched, one },
                Err(why) => Newer::FetchFailed(why),
            }
        }
    }
}

/// What going back needs before anything is switched.
pub enum Back { Busy, NoLock(String), NoPrevious, Previous { id: String, one: UpdateLock } }

/// The update lock, then the id of the previous build. No network, no release guard.
pub fn back(dirs: &Dirs, cache: &Path) -> Back {
    let one = match UpdateLock::try_take(cache) {
        Ok(Some(one)) => one,
        Ok(None) => return Back::Busy,
        Err(why) => return Back::NoLock(why.to_string()),
    };
    match layout::previous(dirs) {
        Some(id) => Back::Previous { id, one },
        None => Back::NoPrevious,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::RUSTAM;
    use crate::feed::Trouble;
    use rustam_build::Build;
    use rustam_testdir::TestDir;
    use std::cell::Cell;
    use std::fs;

    fn package(parent: &Path, name: &str) -> Package {
        let dir = parent.join(name);
        fs::create_dir_all(&dir).unwrap();
        for &binary in RUSTAM.binaries { fs::write(dir.join(binary), format!("{name}-{binary}")).unwrap() }
        let build = Build { version: name.into(), release: true, commit: None, commit_time: None, dirty: false };
        Package::seal(&RUSTAM, &dir, &build).unwrap()
    }

    struct UnusedTransport;
    impl Transport for UnusedTransport {
        fn get(&self, url: &str, _: u64, _: std::time::Duration, _: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Trouble> {
            panic!("unexpected fetch: {url}")
        }
    }

    #[test]
    fn placing_twice_reports_fresh_then_existing() {
        let td = TestDir::new("update-command", "place");
        let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
        let package = package(&td, "one");
        let lock = Lock::take(&dirs).unwrap();
        let first = place(&dirs, &lock, &package.dir).unwrap();
        assert!(first.fresh);
        assert_eq!(first.id, package.id);
        assert_eq!(first.label, package.build.label());
        assert_eq!(first.dir, dirs.version(&package.id));
        drop(first);
        let second = place(&dirs, &lock, &package.dir).unwrap();
        assert!(!second.fresh);
        assert_eq!(second.id, package.id);
    }

    #[test]
    fn making_current_returns_steps_and_previous_build() {
        let td = TestDir::new("update-command", "current");
        let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
        let (first, second) = (package(&td, "one"), package(&td, "two"));
        let lock = Lock::take(&dirs).unwrap();
        let first_placed = place(&dirs, &lock, &first.dir).unwrap();
        let first_current = make_current(&dirs, &lock, &first_placed.id).unwrap();
        assert!(!first_current.steps.is_empty());
        let second_placed = place(&dirs, &lock, &second.dir).unwrap();
        let current = make_current(&dirs, &lock, &second_placed.id).unwrap();
        assert!(current.changed);
        assert_eq!(current.from.as_deref(), Some(first.id.as_str()));
        assert!(!current.steps.is_empty());
        assert!(current.not_collected.is_none());
        let again = make_current(&dirs, &lock, &second_placed.id).unwrap();
        assert!(!again.changed);
        assert!(again.steps.iter().all(|step| !step.changed));
    }

    #[test]
    fn only_managed_releases_update_themselves_and_developer_builds_where_the_program_says() {
        let follows = App { developer_builds_update: true, ..RUSTAM };
        for app in [&RUSTAM, &follows] {
            assert_eq!(updates_itself(app, &Origin::Outside), Err(NotHere::Outside));
            assert_eq!(updates_itself(app, &Origin::Managed { id: "one".into(), release: true }), Ok(()));
        }
        assert_eq!(updates_itself(&RUSTAM, &Origin::Managed { id: "one".into(), release: false }), Err(NotHere::Developer));
        assert_eq!(updates_itself(&follows, &Origin::Managed { id: "one".into(), release: false }), Ok(()));
    }

    #[test]
    fn looking_for_newer_stops_at_guard_lock_or_check() {
        let td = TestDir::new("update-command", "newer");
        let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
        let cache = td.join("cache");
        let called = Cell::new(false);
        let check = || { called.set(true); Check::UpToDate { published: None } };
        let origin = Origin::Managed { id: "one".into(), release: true };
        let mut available = |_: &Release| panic!("unexpected release");
        let mut progress = |_| panic!("unexpected progress");
        assert!(matches!(newer(&dirs, &cache, &Origin::Outside, &check, &UnusedTransport, &mut available, &mut progress), Newer::NotHere(NotHere::Outside)));
        assert!(!called.get());
        assert!(!cache.exists());

        let other = UpdateLock::try_take(&cache).unwrap().unwrap();
        assert!(matches!(newer(&dirs, &cache, &origin, &check, &UnusedTransport, &mut available, &mut progress), Newer::Busy));
        assert!(!called.get());
        drop(other);

        assert!(matches!(newer(&dirs, &cache, &origin, &check, &UnusedTransport, &mut available, &mut progress), Newer::UpToDate));
        assert!(called.get());
        assert!(matches!(newer(&dirs, &cache, &origin, &|| Check::Failed(Why::NoKeys), &UnusedTransport, &mut available, &mut progress), Newer::CheckFailed(Why::NoKeys)));
    }

    #[test]
    fn going_back_needs_a_previous_build() {
        let td = TestDir::new("update-command", "back");
        let dirs = Dirs::under(&RUSTAM, &td.join("prefix"));
        let cache = td.join("cache");
        assert!(matches!(back(&dirs, &cache), Back::NoPrevious));
        let (first, second) = (package(&td, "one"), package(&td, "two"));
        let lock = Lock::take(&dirs).unwrap();
        let first_placed = place(&dirs, &lock, &first.dir).unwrap();
        make_current(&dirs, &lock, &first_placed.id).unwrap();
        let second_placed = place(&dirs, &lock, &second.dir).unwrap();
        make_current(&dirs, &lock, &second_placed.id).unwrap();
        assert!(matches!(back(&dirs, &cache), Back::Previous { id, one: _one } if id == first.id));
    }
}
