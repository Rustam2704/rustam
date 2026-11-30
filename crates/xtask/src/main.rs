//! Project tasks. `cargo run --release -p xtask -- install [--prefix <dir>]` builds rustam, stages the build as a package
//! (the four programs, the desktop entry and the icons) and has the package's own `rustam-ctl` seal and install it: what
//! an install does to the user's folders is owned by `rustam-update` (`rustam-ctl package` and `rustam-ctl install`).
//!
//! `cargo run --release -p xtask -- dist [--out DIR]` makes the release archive of this machine's platform: it builds the
//! clean, committed tree with `RUSTAM_BUILD_RELEASE=1` into `target/dist-build`, stages and seals the package like
//! `install` does, and writes `rustam-<version>-<platform>.tar.gz` (the package's files at the top level, sorted, owner
//! 0, the commit's time, no gzip name or time: the same commit gives the same bytes) and the `.json` beside it with the
//! size, the SHA-256 and the unpacked size that the release tool puts into the signed manifest. Nothing is signed,
//! uploaded or installed.

use std::fs;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const BINARIES: [&str; 4] = ["rustam-session", "rustam-ctl", "rustam-work", "rustam"];
const ICON_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];
const USAGE: &str = "usage: xtask install [--prefix <dir>]\n       xtask dist [--out <dir>]\n\n\
    install   build rustam, rustam-ctl and rustam-session in release mode, stage the build as a package and install it\n\
    \x20         as the current build next to the one before it, with the launcher and icons\n\
    \x20         (default prefix: $HOME/.local; the package is target/install/package)\n\
    dist      build the committed, clean tree as a release (version = the workspace's), and write the archive\n\
    \x20         rustam-<version>-<platform>.tar.gz and its .json (size, sha256, unpacked) to <dir>\n\
    \x20         (default: target/dist; the build is in target/dist-build)\n";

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

/// Builds the programs into `target_dir`; `told` is what the binaries learn about their source.
fn build(root: &Path, target_dir: &Path, told: &[(&'static str, String)]) -> io::Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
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
        .arg(target_dir)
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
    build(&root, &root.join("target/install"), &identity(&root)).map_err(fail)?;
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

/// The identity of a release: the commit and its time, and `RUSTAM_BUILD_RELEASE=1`. A release is built from a commit
/// and from nothing else, so no commit or a changed tree is refused.
fn release_identity(root: &Path) -> Result<Vec<(&'static str, String)>, String> {
    let mut told = identity(root);
    if told.is_empty() { return Err(format!("a release needs a commit, and {} has none", root.display())) }
    if told.iter().any(|(name, _)| *name == "RUSTAM_BUILD_DIRTY") {
        return Err("the tree differs from its commit (crates, vendor, Cargo.toml, Cargo.lock, .cargo or dist): commit first".into());
    }
    told.push(("RUSTAM_BUILD_RELEASE", "1".to_string()));
    Ok(told)
}

/// `[workspace.package] version` of the root `Cargo.toml`'s text.
fn workspace_version(manifest: &str) -> Option<String> {
    let table: toml::Table = manifest.parse().ok()?;
    Some(table.get("workspace")?.get("package")?.get("version")?.as_str()?.to_string())
}

/// Every file of `dir` (relative path with `/`, sorted) and every folder they need; a link, a device or the like is an error.
fn package_entries(dir: &Path) -> io::Result<BTreeMap<String, Option<PathBuf>>> {
    fn walk(base: &Path, dir: &Path, found: &mut BTreeMap<String, Option<PathBuf>>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() { walk(base, &path, found)?; continue }
            if !meta.is_file() { return Err(io::Error::other(format!("{} is neither a file nor a folder", path.display()))) }
            let relative = path.strip_prefix(base).map_err(io::Error::other)?;
            let name = relative.to_str().ok_or_else(|| io::Error::other(format!("{} is not text", path.display())))?.to_string();
            for (at, _) in name.match_indices('/') { found.insert(name[..at].to_string(), None); }
            found.insert(name, Some(path));
        }
        Ok(())
    }
    let mut found = BTreeMap::new();
    walk(dir, dir, &mut found)?;
    Ok(found)
}

/// Writes the package in `package` as a gzipped tar to `out` and returns the sum of the file sizes. Entries are in path
/// order; the owner is 0 with no names; every time is `mtime`; the programs and folders are 0755, the rest 0644; the
/// gzip header has no name and time 0, so the same files and time give the same bytes.
fn write_archive(package: &Path, mtime: u64, out: impl Write) -> io::Result<u64> {
    let gz = flate2::GzBuilder::new().mtime(0).write(out, flate2::Compression::best());
    let mut tar = tar::Builder::new(gz);
    let mut unpacked = 0;
    for (name, file) in package_entries(package)? {
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("")?;
        header.set_groupname("")?;
        header.set_mtime(mtime);
        match file {
            None => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                tar.append_data(&mut header, format!("{name}/"), io::empty())?;
            }
            Some(path) => {
                let bytes = fs::read(&path)?;
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(if BINARIES.contains(&name.as_str()) { 0o755 } else { 0o644 });
                header.set_size(bytes.len() as u64);
                unpacked += bytes.len() as u64;
                tar.append_data(&mut header, &name, bytes.as_slice())?;
            }
        }
    }
    tar.into_inner()?.finish()?;
    Ok(unpacked)
}

/// The size and the SHA-256 (hex) of a file.
fn size_and_sha256(path: &Path) -> io::Result<(u64, String)> {
    let mut file = fs::File::open(path)?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let (mut buffer, mut size) = (vec![0u8; 1 << 16], 0u64);
    loop {
        let got = file.read(&mut buffer)?;
        if got == 0 { break }
        context.update(&buffer[..got]);
        size += got as u64;
    }
    Ok((size, context.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()))
}

/// Runs the package's `rustam-ctl` with `args` and returns what it printed on stdout, trimmed.
fn ctl_output(package: &Path, args: &[&std::ffi::OsStr]) -> io::Result<String> {
    let program = package.join("rustam-ctl");
    let out = Command::new(&program).args(args).stderr(std::process::Stdio::inherit()).output().map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", program.display())))?;
    if !out.status.success() { return Err(io::Error::other(format!("{} {}: {}", program.display(), args.first().map(|a| a.to_string_lossy()).unwrap_or_default(), out.status))) }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn dist(args: &[String]) -> Result<(), String> {
    let mut out: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--out" => out = Some(it.next().ok_or("--out needs a directory")?.into()),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let fail = |e: io::Error| e.to_string();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().map_err(fail)?;
    let out = match out {
        Some(p) if p.is_relative() => std::env::current_dir().map_err(fail)?.join(p),
        Some(p) => p,
        None => root.join("target/dist"),
    };
    let told = release_identity(&root)?;
    let version = workspace_version(&fs::read_to_string(root.join("Cargo.toml")).map_err(fail)?).ok_or("Cargo.toml has no [workspace.package] version")?;
    let time: u64 = told.iter().find(|(name, _)| *name == "RUSTAM_BUILD_COMMIT_TIME").and_then(|(_, t)| t.parse().ok()).ok_or("the commit time is not a number")?;
    let target = root.join("target/dist-build");
    build(&root, &target, &told).map_err(fail)?;
    let package = target.join("package");
    stage(&target.join("release"), &root.join("dist"), &package).map_err(fail)?;
    let sealed = ctl_output(&package, &["package".as_ref(), package.as_os_str()]).map_err(fail)?;
    let id = sealed.lines().last().unwrap_or_default().trim();
    if id != version { return Err(format!("the package's id is {id:?} but the workspace version is {version:?}")) }
    let platform = ctl_output(&package, &["platform".as_ref()]).map_err(fail)?;
    fs::create_dir_all(&out).map_err(fail)?;
    let name = format!("rustam-{version}-{platform}.tar.gz");
    let archive = out.join(&name);
    let unpacked = write_archive(&package, time, io::BufWriter::new(fs::File::create(&archive).map_err(fail)?)).map_err(fail)?;
    let (size, sha256) = size_and_sha256(&archive).map_err(fail)?;
    let description = out.join(format!("rustam-{version}-{platform}.json"));
    let json = serde_json::json!({ "platform": platform, "version": version, "file": name, "size": size, "sha256": sha256, "unpacked": unpacked });
    fs::write(&description, format!("{}\n", serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?)).map_err(fail)?;
    println!("{}\n{}\nsize {size}\nsha256 {sha256}", archive.display(), description.display());
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(name @ ("install" | "dist")) => match if name == "dist" { dist(&args[1..]) } else { install(&args[1..]) } {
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

    #[test]
    fn the_workspace_version_is_read_from_the_root_manifest() {
        let text = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nedition = \"2024\"\nversion = \"1.2.3\"\n\n[workspace.dependencies]\nx = { version = \"9\" }\n";
        assert_eq!(workspace_version(text).as_deref(), Some("1.2.3"));
        assert_eq!(workspace_version("[package]\nversion = \"4\"\n"), None);
        assert_eq!(workspace_version("not toml ["), None);
    }

    #[test]
    fn a_release_is_refused_without_a_commit_and_with_a_changed_tree() {
        let tmp = Tmp::new("release");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join("crates/a")).unwrap();
        fs::write(repo.join("crates/a/lib.rs"), "one").unwrap();
        run_git(&repo, &["init", "-q"]);
        assert!(release_identity(&repo).unwrap_err().contains("needs a commit"));
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "first"]);
        let told = release_identity(&repo).unwrap();
        assert_eq!(told.last(), Some(&("RUSTAM_BUILD_RELEASE", "1".to_string())));
        assert!(told.iter().any(|(name, value)| *name == "RUSTAM_BUILD_COMMIT_TIME" && value == "1795953600"));
        fs::write(repo.join("crates/a/lib.rs"), "two").unwrap();
        assert!(release_identity(&repo).unwrap_err().contains("commit first"));
        let plain = tmp.0.join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(release_identity(&plain).is_err());
    }

    fn archive_of(package: &Path, mtime: u64) -> (Vec<u8>, u64) {
        let mut bytes = Vec::new();
        let unpacked = write_archive(package, mtime, &mut bytes).unwrap();
        (bytes, unpacked)
    }

    #[test]
    fn the_archive_is_sorted_owned_by_nobody_and_the_same_bytes_every_time() {
        let tmp = Tmp::new("archive");
        let (built, dist) = fixture(&tmp);
        let package = tmp.0.join("package");
        stage(&built, &dist, &package).unwrap();
        fs::write(package.join("BUILD.json"), "{}").unwrap();
        let (first, unpacked) = archive_of(&package, 1795953600);
        // the whole package again, later: only the files' own times differ
        stage(&built, &dist, &package).unwrap();
        fs::write(package.join("BUILD.json"), "{}").unwrap();
        assert_eq!(archive_of(&package, 1795953600).0, first);
        assert_ne!(archive_of(&package, 1795953601).0, first, "the time is in the headers");
        // gzip: no name flag, time 0
        assert_eq!(&first[..2], &[0x1f, 0x8b]);
        assert_eq!(first[3], 0, "no file name");
        assert_eq!(&first[4..8], &[0, 0, 0, 0]);
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(first.as_slice()));
        let mut seen = Vec::new();
        let mut sum = 0;
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header();
            let name = String::from_utf8(entry.path_bytes().into_owned()).unwrap();
            assert_eq!((header.uid().unwrap(), header.gid().unwrap(), header.mtime().unwrap()), (0, 0, 1795953600), "{name}");
            assert_eq!((header.username().unwrap(), header.groupname().unwrap()), (Some(""), Some("")), "{name}");
            let is_dir = header.entry_type() == tar::EntryType::Directory;
            let program = BINARIES.contains(&name.as_str());
            assert_eq!(header.mode().unwrap(), if is_dir || program { 0o755 } else { 0o644 }, "{name}");
            assert_eq!(is_dir, name.ends_with('/'), "{name}");
            if !is_dir { sum += header.size().unwrap() }
            seen.push(name);
        }
        let mut sorted = seen.clone();
        sorted.sort();
        assert_eq!(seen, sorted);
        // 4 programs + BUILD.json + desktop entry + 8 icons, and the folders they need
        assert_eq!(seen.iter().filter(|n| !n.ends_with('/')).count(), 14);
        assert_eq!(seen.iter().filter(|n| n.ends_with('/')).count(), 4 + 8 * 2);
        assert!(seen.contains(&"share/icons/hicolor/16x16/apps/".to_string()) && seen.contains(&"share/".to_string()));
        assert_eq!(unpacked, sum);
        let expected: u64 = tree(&package).iter().map(|(_, bytes, _)| bytes.len() as u64).sum();
        assert_eq!(unpacked, expected);
    }
}
