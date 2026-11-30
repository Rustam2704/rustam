//! Project tasks. `cargo run --release -p xtask -- install [--prefix <dir>]` builds rustam, stages the build as a package
//! (the four programs, the desktop entry and the icons) and has the package's own `rustam-ctl` seal and install it: what
//! an install does to the user's folders is owned by `rustam-update` (`rustam-ctl package` and `rustam-ctl install`).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const BINARIES: [&str; 4] = ["rustam-session", "rustam-ctl", "rustam-work", "rustam"];
const ICON_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];
const USAGE: &str = "usage: xtask install [--prefix <dir>]\n\n\
    install   build rustam, rustam-ctl and rustam-session in release mode, stage the build as a package and install it\n\
    \x20         as the current build next to the one before it, with the launcher and icons\n\
    \x20         (default prefix: $HOME/.local; the package is target/install/package)\n";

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

/// Makes `package` anew from the built programs, the desktop entry as it is (the layout replaces `@BIN@`) and the icons.
fn stage(built: &Path, dist: &Path, package: &Path) -> io::Result<()> {
    let put = |from: PathBuf, to: PathBuf, mode: u32| -> io::Result<()> {
        let describe = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", from.display()));
        if let Some(parent) = to.parent() { fs::create_dir_all(parent)? }
        fs::copy(&from, &to).map_err(describe)?;
        fs::set_permissions(&to, fs::Permissions::from_mode(mode))
    };
    // every source is there before anything of the old package is removed
    for name in BINARIES { fs::metadata(built.join(name)).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", built.join(name).display())))?; }
    if fs::symlink_metadata(package).is_ok() { fs::remove_dir_all(package)? }
    fs::create_dir_all(package)?;
    for name in BINARIES { put(built.join(name), package.join(name), 0o755)? }
    put(dist.join("rustam.desktop"), package.join("share/applications/rustam.desktop"), 0o644)?;
    for size in ICON_SIZES {
        put(dist.join(format!("icons/rustam-{size}.png")), package.join(format!("share/icons/hicolor/{size}x{size}/apps/rustam.png")), 0o644)?;
    }
    Ok(())
}

/// Runs the package's `rustam-ctl` with `args`; its output goes straight through.
fn ctl(package: &Path, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let program = package.join("rustam-ctl");
    let status = Command::new(&program).args(args).status().map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", program.display())))?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("{} {}: {status}", program.display(), args.first().map(|a| a.to_string_lossy()).unwrap_or_default()))) }
}

/// The folder the programs are linked in: `<prefix>/bin`, else `$XDG_BIN_HOME` when it is an absolute path, else
/// `$HOME/.local/bin` (as `rustam_update` has it).
fn bin_dir(prefix: Option<&Path>, lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> io::Result<PathBuf> {
    let absolute = |name: &str| lookup(name).map(PathBuf::from).filter(|p| p.is_absolute());
    match prefix {
        Some(prefix) => Ok(prefix.join("bin")),
        None => absolute("XDG_BIN_HOME").or_else(|| absolute("HOME").map(|h| h.join(".local/bin"))).ok_or_else(|| io::Error::other("HOME is not set to an absolute path")),
    }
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
    let bin = bin_dir(prefix.as_deref(), &|name| std::env::var_os(name)).map_err(fail)?;
    build(&root).map_err(fail)?;
    let package = root.join("target/install/package");
    stage(&root.join("target/install/release"), &root.join("dist"), &package).map_err(fail)?;
    ctl(&package, &["package".as_ref(), package.as_os_str()]).map_err(fail)?;
    let mut install: Vec<&std::ffi::OsStr> = vec!["install".as_ref(), package.as_os_str()];
    if let Some(prefix) = &prefix { install.extend(["--prefix".as_ref(), prefix.as_os_str()]) }
    ctl(&package, &install).map_err(fail)?;
    let out = Command::new(bin.join("rustam")).arg("--version").output().map_err(fail)?;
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

    /// A fake built directory and a fake `dist` in `tmp`.
    fn fixture(tmp: &Tmp) -> (PathBuf, PathBuf) {
        let built = tmp.0.join("built");
        let dist = tmp.0.join("dist");
        fs::create_dir_all(&built).unwrap();
        fs::create_dir_all(dist.join("icons")).unwrap();
        for name in BINARIES {
            fs::write(built.join(name), format!("binary {name}")).unwrap();
        }
        for size in ICON_SIZES {
            fs::write(dist.join(format!("icons/rustam-{size}.png")), format!("png {size}")).unwrap();
        }
        fs::write(dist.join("rustam.desktop"), "Exec=@BIN@/rustam\n").unwrap();
        (built, dist)
    }

    /// Every file under `dir` (relative path, bytes, mode), sorted.
    fn tree(dir: &Path) -> Vec<(String, Vec<u8>, u32)> {
        fn walk(base: &Path, dir: &Path, found: &mut Vec<(String, Vec<u8>, u32)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { walk(base, &path, found) } else {
                    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                    found.push((path.strip_prefix(base).unwrap().to_string_lossy().into_owned(), fs::read(&path).unwrap(), mode));
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, dir, &mut found);
        found.sort();
        found
    }

    #[test]
    fn the_package_holds_the_programs_the_template_as_it_is_and_eight_icons() {
        let tmp = Tmp::new("stage");
        let (built, dist) = fixture(&tmp);
        let package = tmp.0.join("target/install/package");
        // an old package with a file that no longer belongs is gone
        fs::create_dir_all(package.join("share")).unwrap();
        fs::write(package.join("stale"), "old").unwrap();
        stage(&built, &dist, &package).unwrap();
        let mut expected: Vec<(String, Vec<u8>, u32)> = BINARIES.iter().map(|n| (n.to_string(), format!("binary {n}").into_bytes(), 0o755)).collect();
        expected.push(("share/applications/rustam.desktop".into(), fs::read(dist.join("rustam.desktop")).unwrap(), 0o644));
        for size in ICON_SIZES {
            expected.push((format!("share/icons/hicolor/{size}x{size}/apps/rustam.png"), format!("png {size}").into_bytes(), 0o644));
        }
        expected.sort();
        assert_eq!(tree(&package), expected);
        assert_eq!(fs::read(package.join("share/applications/rustam.desktop")).unwrap(), b"Exec=@BIN@/rustam\n", "the placeholder stays");
    }

    #[test]
    fn a_missing_program_leaves_the_old_package_alone() {
        let tmp = Tmp::new("stage-missing");
        let (built, dist) = fixture(&tmp);
        let package = tmp.0.join("package");
        stage(&built, &dist, &package).unwrap();
        let before = tree(&package);
        fs::remove_file(built.join("rustam-ctl")).unwrap();
        assert!(stage(&built, &dist, &package).unwrap_err().to_string().contains("rustam-ctl"));
        assert_eq!(tree(&package), before);
    }

    #[test]
    fn the_programs_are_linked_in_bin_of_the_prefix_or_of_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |name: &str| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| std::ffi::OsString::from(v));
        assert_eq!(bin_dir(Some(Path::new("/p")), &env(&[("HOME", "/home/u")])).unwrap(), Path::new("/p/bin"));
        assert_eq!(bin_dir(None, &env(&[("HOME", "/home/u")])).unwrap(), Path::new("/home/u/.local/bin"));
        assert_eq!(bin_dir(None, &env(&[("HOME", "/home/u"), ("XDG_BIN_HOME", "/b")])).unwrap(), Path::new("/b"));
        assert!(bin_dir(None, &env(&[("HOME", "rel")])).is_err());
        assert!(bin_dir(None, &env(&[])).is_err());
    }
}
