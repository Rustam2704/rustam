//! Project tasks. `cargo run --release -p xtask -- install [--prefix <dir>]` builds and installs rustam.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const BINARIES: [&str; 4] = ["rustam-session", "rustam-ctl", "rustam-work", "rustam"];
const ICON_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];
const USAGE: &str = "usage: xtask install [--prefix <dir>]\n\n\
    install   build rustam, rustam-ctl and rustam-session in release mode and install them\n\
    \x20         with the launcher and icons (default prefix: $HOME/.local)\n";

/// Directories the installer works with; all of them are passed in.
struct Layout {
    /// Directory holding the built binaries.
    built: PathBuf,
    /// The `dist` directory of the workspace.
    dist: PathBuf,
    /// Absolute destination directory of the binaries.
    bin: PathBuf,
    /// Destination data directory (icons, applications).
    data: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
enum Status {
    Installed,
    Unchanged,
}

#[derive(Debug)]
struct Step {
    path: PathBuf,
    status: Status,
}

/// One file to install: its content and where it goes.
struct Item {
    content: Vec<u8>,
    dest: PathBuf,
    mode: u32,
}

fn lookup_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// Resolves `(bin, data)` from the optional `--prefix` and the environment.
fn resolve_dirs(
    prefix: Option<&Path>,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> io::Result<(PathBuf, PathBuf)> {
    let home = || {
        env("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .ok_or_else(|| io::Error::other("HOME is not set to an absolute path"))
    };
    let (root, data) = match prefix {
        Some(p) => (p.to_path_buf(), p.join("share")),
        None => {
            let root = home()?.join(".local");
            let data = match env("XDG_DATA_HOME").map(PathBuf::from) {
                Some(d) if d.is_absolute() => d,
                _ => root.join("share"),
            };
            (root, data)
        }
    };
    Ok((root.join("bin"), data))
}

fn read_source(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Reads every source first, so a missing file leaves nothing written.
fn collect_items(layout: &Layout) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    for name in BINARIES {
        items.push(Item {
            content: read_source(&layout.built.join(name))?,
            dest: layout.bin.join(name),
            mode: 0o755,
        });
    }
    for size in ICON_SIZES {
        items.push(Item {
            content: read_source(&layout.dist.join(format!("icons/rustam-{size}.png")))?,
            dest: layout.data.join(format!("icons/hicolor/{size}x{size}/apps/rustam.png")),
            mode: 0o644,
        });
    }
    let desktop = String::from_utf8(read_source(&layout.dist.join("rustam.desktop"))?)
        .map_err(io::Error::other)?
        .replace("@BIN@", &layout.bin.to_string_lossy());
    items.push(Item {
        content: desktop.into_bytes(),
        dest: layout.data.join("applications/rustam.desktop"),
        mode: 0o644,
    });
    Ok(items)
}

/// Stage a changed item beside its destination. The caller publishes all staged items only after every write succeeds.
fn write_item(item: &Item) -> io::Result<Option<PathBuf>> {
    if fs::symlink_metadata(&item.dest).is_ok_and(|meta| meta.file_type().is_file() && meta.permissions().mode() & 0o777 == item.mode)
        && fs::read(&item.dest).is_ok_and(|old| old == item.content) { return Ok(None); }
    // A directory cannot be replaced by a file: say so now, in the first phase, while nothing has been changed.
    if fs::symlink_metadata(&item.dest).is_ok_and(|meta| meta.file_type().is_dir()) {
        return Err(io::Error::other(format!("{} is a directory", item.dest.display())));
    }
    let dir = item.dest.parent().ok_or_else(|| io::Error::other("destination has no directory"))?;
    fs::create_dir_all(dir)?;
    let name = item.dest.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.new-{}", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(item.mode)
            .open(&tmp)?;
        // The creation mode is filtered by the umask; set it exactly.
        file.set_permissions(fs::Permissions::from_mode(item.mode))?;
        file.write_all(&item.content)?;
        file.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map(|()| Some(tmp))
}

/// Removes temporary files that will not be renamed.
fn remove_staged<'a>(paths: impl Iterator<Item = &'a PathBuf>) {
    for path in paths { let _ = fs::remove_file(path); }
}

fn install_files(layout: &Layout) -> io::Result<Vec<Step>> {
    let items = collect_items(layout)?;
    // Phase one: every changed item is written beside its destination. An error here changes no destination.
    let mut staged: Vec<Option<PathBuf>> = Vec::new();
    for item in &items {
        match write_item(item) {
            Ok(tmp) => staged.push(tmp),
            Err(error) => {
                remove_staged(staged.iter().flatten());
                return Err(error);
            }
        }
    }
    // Phase two: the renames, in the order of `items` (the window's binary after the others).
    let mut dirs = std::collections::BTreeSet::new();
    let mut steps = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let status = if let Some(tmp) = &staged[index] {
            if let Err(error) = fs::rename(tmp, &item.dest) {
                remove_staged(staged[index..].iter().flatten());
                return Err(error);
            }
            dirs.insert(item.dest.parent().unwrap().to_path_buf());
            Status::Installed
        } else { Status::Unchanged };
        steps.push(Step { path: item.dest.clone(), status });
    }
    for dir in dirs { fs::File::open(dir)?.sync_all()?; }
    Ok(steps)
}

/// The compile-time variables that tell a binary what it was built from (`rustam_proto::build::Build::own`).
const BUILD_VARIABLES: [&str; 4] =
    ["RUSTAM_BUILD_RELEASE", "RUSTAM_BUILD_COMMIT", "RUSTAM_BUILD_COMMIT_TIME", "RUSTAM_BUILD_DIRTY"];

/// The output of `git <args>` in `root`, trimmed; `None` when git is missing or the command fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").current_dir(root).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What the build is told about its source: the commit, its committer time, and `RUSTAM_BUILD_DIRTY=1` when the
/// files that make the binaries differ from the commit. Without git, outside a work tree or before the first commit
/// nothing is told (one line on stderr) and the build is a plain developer build.
fn identity(root: &Path) -> Vec<(&'static str, String)> {
    let (Some(commit), Some(time)) = (git(root, &["rev-parse", "HEAD"]), git(root, &["log", "-1", "--format=%ct"])) else {
        eprintln!("xtask: the commit is unknown (git is missing, {} is not a work tree, or it has no commit)", root.display());
        return Vec::new();
    };
    let mut told = vec![("RUSTAM_BUILD_COMMIT", commit), ("RUSTAM_BUILD_COMMIT_TIME", time)];
    let changes = git(root, &["status", "--porcelain", "--", "crates", "vendor", "Cargo.toml", "Cargo.lock", ".cargo", "dist"]);
    if changes.is_some_and(|text| !text.is_empty()) {
        told.push(("RUSTAM_BUILD_DIRTY", "1".to_string()));
    }
    told
}

fn build(root: &Path) -> io::Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let told = identity(root);
    let mut command = Command::new(cargo);
    // A variable of the caller's shell that this build does not set must not reach the binaries.
    for name in BUILD_VARIABLES.iter().filter(|name| !told.iter().any(|(set, _)| set == *name)) {
        command.env_remove(name);
    }
    command.envs(told.iter().map(|(name, value)| (*name, value)));
    let status = command
        .current_dir(root)
        .args(["build", "--release", "--locked", "-p", "rustam", "-p", "rustam-ctl"])
        .args(["-p", "rustam-session", "--target-dir"])
        .arg(root.join("target/install"))
        .status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("build failed: {status}"))) }
}

fn install(args: &[String]) -> Result<(), String> {
    let mut prefix: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--prefix" => {
                prefix = Some(it.next().ok_or("--prefix needs a directory")?.into());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let fail = |e: io::Error| e.to_string();
    let prefix = match prefix {
        Some(p) if p.is_relative() => Some(std::env::current_dir().map_err(fail)?.join(p)),
        p => p,
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().map_err(fail)?;
    let (bin, data) = resolve_dirs(prefix.as_deref(), &lookup_env).map_err(fail)?;
    build(&root).map_err(fail)?;
    let layout =
        Layout { built: root.join("target/install/release"), dist: root.join("dist"), bin, data };
    for step in install_files(&layout).map_err(fail)? {
        let word = if step.status == Status::Installed { "installed" } else { "unchanged" };
        println!("{word} {}", step.path.display());
    }
    let out = Command::new(layout.bin.join("rustam")).arg("--version").output().map_err(fail)?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some("install") => match install(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("xtask: {msg}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("xtask-test-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// `git <args>` in `dir` with the author and the committer fixed, so a commit has the same time on every run.
    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_DATE", "2026-11-29T12:00:00+0000")
            .env("GIT_COMMITTER_DATE", "2026-11-29T12:00:00+0000")
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn the_identity_is_the_commit_its_time_and_whether_the_tree_differs() {
        let tmp = Tmp::new("identity");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join("crates/a")).unwrap();
        fs::write(repo.join("crates/a/lib.rs"), "one").unwrap();
        fs::write(repo.join("notes.txt"), "not part of a build").unwrap();
        // no commit yet: nothing is told
        run_git(&repo, &["init", "-q"]);
        assert!(identity(&repo).is_empty());
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "first"]);
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let clean = identity(&repo);
        assert_eq!(clean, [("RUSTAM_BUILD_COMMIT", head.clone()), ("RUSTAM_BUILD_COMMIT_TIME", "1795953600".to_string())]);
        // a file outside the build's directories is not a change to the binaries
        fs::write(repo.join("notes.txt"), "changed").unwrap();
        assert_eq!(identity(&repo), clean);
        fs::write(repo.join("crates/a/lib.rs"), "two").unwrap();
        let dirty = identity(&repo);
        assert_eq!(dirty.len(), 3);
        assert_eq!(dirty[2], ("RUSTAM_BUILD_DIRTY", "1".to_string()));
        // a new file under crates/ is a change too
        run_git(&repo, &["checkout", "-q", "--", "crates/a/lib.rs"]);
        assert_eq!(identity(&repo), clean);
        fs::write(repo.join("crates/a/new.rs"), "x").unwrap();
        assert_eq!(identity(&repo).len(), 3);
        // not a repository
        let plain = tmp.0.join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(identity(&plain).is_empty());
    }

    fn fixture(tmp: &Tmp) -> Layout {
        let built = tmp.0.join("built");
        let dist = tmp.0.join("dist");
        fs::create_dir_all(&built).unwrap();
        fs::create_dir_all(dist.join("icons")).unwrap();
        for name in BINARIES {
            fs::write(built.join(name), format!("binary {name} v1")).unwrap();
        }
        for size in ICON_SIZES {
            fs::write(dist.join(format!("icons/rustam-{size}.png")), format!("png {size}")).unwrap();
        }
        fs::write(dist.join("rustam.desktop"), "Exec=@BIN@/rustam\n").unwrap();
        Layout { built, dist, bin: tmp.0.join("prefix/bin"), data: tmp.0.join("prefix/share") }
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn fresh_install() {
        let tmp = Tmp::new("fresh");
        let l = fixture(&tmp);
        let steps = install_files(&l).unwrap();
        assert_eq!(steps.len(), 13);
        assert!(steps.iter().all(|s| s.status == Status::Installed));
        // The window's binary is renamed after the other two, the icons and the launcher entry after the binaries.
        let order: Vec<PathBuf> = steps.iter().map(|s| s.path.clone()).collect();
        assert_eq!(order[..4], [l.bin.join("rustam-session"), l.bin.join("rustam-ctl"), l.bin.join("rustam-work"), l.bin.join("rustam")]);
        assert!(order[4..].iter().all(|path| path.starts_with(&l.data)));
        for name in BINARIES {
            assert_eq!(mode(&l.bin.join(name)), 0o755);
        }
        for size in ICON_SIZES {
            let p = l.data.join(format!("icons/hicolor/{size}x{size}/apps/rustam.png"));
            assert_eq!(fs::read_to_string(&p).unwrap(), format!("png {size}"));
            assert_eq!(mode(&p), 0o644);
        }
        let desktop = fs::read_to_string(l.data.join("applications/rustam.desktop")).unwrap();
        assert_eq!(desktop, format!("Exec={}/rustam\n", l.bin.display()));
    }

    #[test]
    fn second_run_changes_nothing() {
        let tmp = Tmp::new("again");
        let l = fixture(&tmp);
        let first = install_files(&l).unwrap();
        let inodes: Vec<u64> = first.iter().map(|s| fs::metadata(&s.path).unwrap().ino()).collect();
        let second = install_files(&l).unwrap();
        assert!(second.iter().all(|s| s.status == Status::Unchanged));
        let after: Vec<u64> = second.iter().map(|s| fs::metadata(&s.path).unwrap().ino()).collect();
        assert_eq!(inodes, after);
    }

    #[test]
    fn changed_source_is_replaced_by_rename() {
        let tmp = Tmp::new("rename");
        let l = fixture(&tmp);
        install_files(&l).unwrap();
        let installed = l.bin.join("rustam");
        let mut old = fs::File::open(&installed).unwrap();
        fs::write(l.built.join("rustam"), "binary rustam v2").unwrap();
        let steps = install_files(&l).unwrap();
        assert_eq!(steps.iter().filter(|s| s.status == Status::Installed).count(), 1);
        let mut buf = String::new();
        old.read_to_string(&mut buf).unwrap();
        assert_eq!(buf, "binary rustam v1");
        assert_eq!(fs::read_to_string(&installed).unwrap(), "binary rustam v2");
        let leftovers = fs::read_dir(&l.bin)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".new-"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn missing_source_writes_nothing() {
        let tmp = Tmp::new("missing");
        let l = fixture(&tmp);
        fs::remove_file(l.built.join("rustam-ctl")).unwrap();
        let err = install_files(&l).unwrap_err();
        assert!(err.to_string().contains("rustam-ctl"));
        assert!(!l.bin.exists());
        assert!(!l.data.exists());
    }

    #[test]
    fn staging_failure_keeps_all_installed_binaries_and_removes_temporary_files() {
        let tmp = Tmp::new("stage-fail");
        let l = fixture(&tmp);
        install_files(&l).unwrap();
        let before = snapshot(&l);
        for name in BINARIES { fs::write(l.built.join(name), format!("changed {name}")).unwrap(); }
        // The destination of an item behind the binaries is a directory: found in phase one, nothing is renamed.
        let icon = l.data.join("icons/hicolor/16x16/apps/rustam.png");
        fs::remove_file(&icon).unwrap();
        fs::create_dir(&icon).unwrap();
        let error = install_files(&l).unwrap_err();
        assert!(error.to_string().contains("is a directory"), "{error}");
        fs::remove_dir(&icon).unwrap();
        fs::write(&icon, "png 16").unwrap();
        fs::set_permissions(&icon, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(snapshot(&l), before, "no destination changed");
        assert_eq!(leftovers(&tmp), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_write_that_fails_on_the_last_item_changes_no_destination_and_leaves_no_temporary_file() {
        if fs::metadata("/proc/self").unwrap().uid() == 0 { return; } // root writes into a read-only directory
        let tmp = Tmp::new("stage-late");
        let l = fixture(&tmp);
        install_files(&l).unwrap();
        let before = snapshot(&l);
        for name in BINARIES { fs::write(l.built.join(name), format!("changed {name}")).unwrap(); }
        for size in ICON_SIZES { fs::write(l.dist.join(format!("icons/rustam-{size}.png")), format!("new png {size}")).unwrap(); }
        fs::write(l.dist.join("rustam.desktop"), "Exec=@BIN@/new\n").unwrap();
        // The launcher entry comes last: its directory refuses the temporary file after eleven items were written.
        let applications = l.data.join("applications");
        fs::set_permissions(&applications, fs::Permissions::from_mode(0o555)).unwrap();
        let result = install_files(&l);
        fs::set_permissions(&applications, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(snapshot(&l), before, "every destination keeps its bytes");
        assert_eq!(leftovers(&tmp), Vec::<PathBuf>::new());
    }

    /// Every destination of the layout with its bytes and mode.
    fn snapshot(l: &Layout) -> Vec<(PathBuf, Vec<u8>, u32)> {
        collect_items(l).unwrap().into_iter().map(|item| (item.dest.clone(), fs::read(&item.dest).unwrap(), mode(&item.dest))).collect()
    }

    /// Temporary files of the installer anywhere under the test directory.
    fn leftovers(tmp: &Tmp) -> Vec<PathBuf> {
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { walk(&path, found); } else if path.to_string_lossy().contains(".new-") { found.push(path); }
            }
        }
        let mut found = Vec::new();
        walk(&tmp.0, &mut found);
        found
    }

    #[test]
    fn equal_bytes_with_wrong_mode_or_a_symlink_are_replaced() {
        let tmp = Tmp::new("mode-link");
        let l = fixture(&tmp);
        install_files(&l).unwrap();
        let window = l.bin.join("rustam");
        fs::set_permissions(&window, fs::Permissions::from_mode(0o644)).unwrap();
        let target = tmp.0.join("target-icon");
        let icon = l.data.join("icons/hicolor/16x16/apps/rustam.png");
        fs::rename(&icon, &target).unwrap();
        std::os::unix::fs::symlink(&target, &icon).unwrap();
        let steps = install_files(&l).unwrap();
        assert_eq!(steps.iter().filter(|step| step.status == Status::Installed).count(), 2);
        assert_eq!(mode(&window), 0o755);
        assert!(fs::symlink_metadata(&icon).unwrap().file_type().is_file());
        assert_eq!(mode(&icon), 0o644);
        assert_eq!(fs::read(&target).unwrap(), fs::read(&icon).unwrap());
    }

    #[test]
    fn dirs_from_environment_and_prefix() {
        let env = |xdg: Option<&'static str>| {
            move |k: &str| match k {
                "HOME" => Some(OsString::from("/home/u")),
                "XDG_DATA_HOME" => xdg.map(OsString::from),
                _ => None,
            }
        };
        let (bin, data) = resolve_dirs(None, &env(None)).unwrap();
        assert_eq!(bin, Path::new("/home/u/.local/bin"));
        assert_eq!(data, Path::new("/home/u/.local/share"));
        let (_, data) = resolve_dirs(None, &env(Some("/x/data"))).unwrap();
        assert_eq!(data, Path::new("/x/data"));
        let (_, data) = resolve_dirs(None, &env(Some("relative"))).unwrap();
        assert_eq!(data, Path::new("/home/u/.local/share"));
        let (bin, data) = resolve_dirs(Some(Path::new("/p")), &env(Some("/x/data"))).unwrap();
        assert_eq!(bin, Path::new("/p/bin"));
        assert_eq!(data, Path::new("/p/share"));
    }
}
