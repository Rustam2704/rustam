use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: xtask install [--prefix <dir>]\n       xtask dist [--out <dir>] [--target <triple>]\n       xtask keygen --out <file>\n\
    \x20      xtask manifest --version <V> --dir <dir> --key <file> [--notes-url <url>] [--attaches-from <A.B.C>] [--base-url <url>]\n\
    \x20      xtask publish --version <V> --key <file> [--gate <program>] [--attaches-from <A.B.C>] [--repo <owner/name>] [--dir <dir>]\n\n\
    install   build @PACKAGES@ in release mode, stage the build as a package and install it\n\
    \x20         as the current build next to the one before it, with the launcher and icons\n\
    \x20         (default prefix: $HOME/.local; the package is target/install/package)\n\
    dist      build the committed, clean tree as a release (version = the workspace's), and write the archive\n\
    \x20         @NAME@-<version>-<platform>.tar.gz and its .json (size, sha256, unpacked) to <dir>\n\
    \x20         (default: target/dist; the build is in target/dist-build); --target builds for another platform\n\
    \x20         (a cross build: the packaged rustam-ctl must run here, as under qemu-user, to name the platform)\n\
    keygen    make a release key pair: the secret key (encrypted with a password of 16 or more characters) goes to <file>,\n\
    \x20         the public key is printed as one line for @KEYS_FILE@\n\
    manifest  check the archives that dist wrote to <dir>, sign the manifest with the key and write <dir>/update.json\n\
    \x20         (the password is asked, or comes from RUSTAM_RELEASE_KEY_PASSWORD)\n\
    publish   take the draft release v<V> on GitHub to a published one: download its archives into <dir>, sign (as manifest\n\
    \x20         does), run the gate, upload update.json, publish; in that order, and a failing step stops there\n\
    \x20         (default dir: target/publish/<V>; default repo: the one in feed.rs; the gate is run as PROGRAM <dir>)\n";

/// The program a release is made of: every name the tool would otherwise spell out.
#[derive(Debug, Clone, Copy)]
pub struct Product<'a> {
    /// Name used in archives, desktop files, icons, keys, and signature comments.
    pub name: &'a str,
    /// Package programs at the top level, mode 0755, in staging order.
    pub binaries: &'a [&'a str],
    /// Cargo packages to build, in order.
    pub packages: &'a [&'a str],
    /// Program handling package, install, and platform.
    pub ctl: &'a str,
    /// Program whose --version is printed after install.
    pub window: &'a str,
    /// The program has a launcher entry: `dist/<name>.desktop` -> `share/applications/<name>.desktop`.
    pub desktop: bool,
    /// Icon sizes in dist/icons: `dist/icons/<name>-<size>.png` -> `share/icons/hicolor/<s>x<s>/apps/<name>.png`. May be empty.
    pub icon_sizes: &'a [u32],
    /// Other files of the package, mode 0644: (path under `dist/`, path in the package). A service's unit file is one.
    pub files: &'a [(&'a str, &'a str)],
    /// Paths whose changes make a build dirty.
    pub sources: &'a [&'a str],
    /// Trusted public keys, relative to the tree root.
    pub keys_file: &'a str,
    /// Which address of an archive `publish` signs into the update list.
    pub addresses: Addresses,
}

/// Where a release's archives are downloaded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addresses {
    /// `https://github.com/<repo>/releases/download/v<V>/<file>`: a public repository.
    Download,
    /// The asset's address in GitHub's API (`https://api.github.com/repos/<repo>/releases/assets/<id>`), which a
    /// program reads with its access token: a private repository, whose download address answers nobody.
    Api,
}

/// The tree a release is made from.
pub struct Tree<'a> {
    pub root: &'a Path,
    /// Default repository address, asked only when manifest or publish needs it.
    pub repository: &'a dyn Fn() -> Result<String, String>,
}

fn english_list(items: &[&str], joiner: &str) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_string(),
        [first, second] => format!("{first} {joiner} {second}"),
        _ => format!("{} {joiner} {}", items[..items.len() - 1].join(", "), items[items.len() - 1]),
    }
}

fn usage(product: &Product<'_>) -> String {
    USAGE
        .replace("@PACKAGES@", &english_list(product.packages, "and"))
        .replace("@NAME@", product.name)
        .replace("@KEYS_FILE@", product.keys_file)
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
fn identity(product: &Product<'_>, root: &Path) -> Vec<(&'static str, String)> {
    let (Some(commit), Some(time)) = (git(root, &["rev-parse", "HEAD"]), git(root, &["log", "-1", "--format=%ct"])) else {
        eprintln!("xtask: the commit is unknown (git is missing, {} is not a work tree, or it has no commit)", root.display());
        return Vec::new();
    };
    let mut told = vec![("RUSTAM_BUILD_COMMIT", commit), ("RUSTAM_BUILD_COMMIT_TIME", time)];
    let mut paths = vec!["status", "--porcelain", "--"];
    paths.extend_from_slice(product.sources);
    let changes = git(root, &paths);
    if changes.is_some_and(|text| !text.is_empty()) {
        told.push(("RUSTAM_BUILD_DIRTY", "1".to_string()));
    }
    told
}

/// Where `build` puts the programs in `target_dir`: cargo writes a build for a named target under that target's triple.
fn built_dir(target_dir: &Path, target: Option<&str>) -> PathBuf {
    match target { Some(triple) => target_dir.join(triple).join("release"), None => target_dir.join("release") }
}

/// Builds the programs into `target_dir`, for the platform `target` names (a triple) or for this one; `told` is what the
/// binaries learn about their source. The caller's CARGO_BUILD_TARGET is not taken: the target is said or there is none,
/// so the programs are where `built_dir` says.
fn build(product: &Product<'_>, root: &Path, target_dir: &Path, target: Option<&str>, told: &[(&'static str, String)]) -> io::Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    // A variable of the caller's shell that this build does not set must not reach the binaries.
    for name in BUILD_VARIABLES.iter().filter(|name| !told.iter().any(|(set, _)| set == *name)) {
        command.env_remove(name);
    }
    command.envs(told.iter().map(|(name, value)| (*name, value)));
    command.env_remove("CARGO_BUILD_TARGET");
    let status = command
        .current_dir(root)
        .args(["build", "--release", "--locked"])
        .args(product.packages.iter().flat_map(|package| ["-p", *package]))
        .arg("--target-dir")
        .arg(target_dir)
        .args(target.map(|triple| ["--target", triple]).into_iter().flatten())
        .status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("build failed: {status}"))) }
}

/// Makes `package` anew from the built programs, the desktop entry as it is (the layout replaces `@BIN@`) and the icons.
fn stage(product: &Product<'_>, built: &Path, dist: &Path, package: &Path) -> io::Result<()> {
    let put = |from: PathBuf, to: PathBuf, mode: u32| -> io::Result<()> {
        let describe = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", from.display()));
        if let Some(parent) = to.parent() { fs::create_dir_all(parent)? }
        fs::copy(&from, &to).map_err(describe)?;
        fs::set_permissions(&to, fs::Permissions::from_mode(mode))
    };
    // every source is there before anything of the old package is removed
    for name in product.binaries { fs::metadata(built.join(name)).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", built.join(name).display())))?; }
    if fs::symlink_metadata(package).is_ok() { fs::remove_dir_all(package)? }
    fs::create_dir_all(package)?;
    for name in product.binaries { put(built.join(name), package.join(name), 0o755)? }
    if product.desktop {
        put(dist.join(format!("{}.desktop", product.name)), package.join(format!("share/applications/{}.desktop", product.name)), 0o644)?;
    }
    for size in product.icon_sizes {
        put(dist.join(format!("icons/{}-{size}.png", product.name)), package.join(format!("share/icons/hicolor/{size}x{size}/apps/{}.png", product.name)), 0o644)?;
    }
    for (from, to) in product.files { put(dist.join(from), package.join(to), 0o644)? }
    Ok(())
}

/// Runs the package's `rustam-ctl` with `args`; its output goes straight through.
fn ctl(product: &Product<'_>, package: &Path, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let program = package.join(product.ctl);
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

fn install(product: &Product<'_>, tree: &Tree<'_>, args: &[String]) -> Result<(), String> {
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
    let root = tree.root.canonicalize().map_err(fail)?;
    let bin = bin_dir(prefix.as_deref(), &|name| std::env::var_os(name)).map_err(fail)?;
    build(product, &root, &root.join("target/install"), None, &identity(product, &root)).map_err(fail)?;
    let package = root.join("target/install/package");
    stage(product, &root.join("target/install/release"), &root.join("dist"), &package).map_err(fail)?;
    ctl(product, &package, &["package".as_ref(), package.as_os_str()]).map_err(fail)?;
    let mut install: Vec<&std::ffi::OsStr> = vec!["install".as_ref(), package.as_os_str()];
    if let Some(prefix) = &prefix { install.extend(["--prefix".as_ref(), prefix.as_os_str()]) }
    ctl(product, &package, &install).map_err(fail)?;
    let out = Command::new(bin.join(product.window)).arg("--version").output().map_err(fail)?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    Ok(())
}

/// The identity of a release: the commit and its time, and `RUSTAM_BUILD_RELEASE=1`. A release is built from a commit
/// and from nothing else, so no commit or a changed tree is refused.
fn release_identity(product: &Product<'_>, root: &Path) -> Result<Vec<(&'static str, String)>, String> {
    let mut told = identity(product, root);
    if told.is_empty() { return Err(format!("a release needs a commit, and {} has none", root.display())) }
    if told.iter().any(|(name, _)| *name == "RUSTAM_BUILD_DIRTY") {
        return Err(format!("the tree differs from its commit ({}): commit first", english_list(product.sources, "or")));
    }
    told.push(("RUSTAM_BUILD_RELEASE", "1".to_string()));
    Ok(told)
}

/// A release's version is three numbers, `a.b.c`, each without a leading zero: what the program accepts in a signed
/// list (`rustam_update::feed`). Anything else would be signed and then refused by every installed copy.
fn release_version(version: &str) -> Result<(), String> {
    let parts: Vec<&str> = version.split('.').collect();
    let number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part.len() == 1 || !part.starts_with('0'));
    if parts.len() == 3 && parts.iter().all(number) { Ok(()) } else { Err(format!("{version:?} is not a release version (three numbers, a.b.c, no leading zeros)")) }
}

/// `[workspace.package] version` of the root `Cargo.toml`'s text.
fn workspace_version(manifest: &str) -> Option<String> {
    let table: toml::Table = manifest.parse().ok()?;
    Some(table.get("workspace")?.get("package")?.get("version")?.as_str()?.to_string())
}

/// The table of the root `Cargo.toml` that `tree_version` reads the version from: `[workspace.package]`, else `[package]`.
fn version_table(manifest: &str) -> &'static str {
    if workspace_version(manifest).is_some() { "[workspace.package]" } else { "[package]" }
}

/// The last line of a publish: where the version is raised after it.
fn raise_hint(table: &str, version: &str) -> String {
    format!("raise the version in Cargo.toml ({table}) to the next one, so developer builds sort above {version}")
}

fn tree_version(manifest: &str) -> Option<String> {
    if let Some(version) = workspace_version(manifest) { return Some(version) }
    let table: toml::Table = manifest.parse().ok()?;
    Some(table.get("package")?.get("version")?.as_str()?.to_string())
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
fn write_archive(product: &Product<'_>, package: &Path, mtime: u64, out: impl Write) -> io::Result<u64> {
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
                header.set_mode(if product.binaries.contains(&name.as_str()) { 0o755 } else { 0o644 });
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
fn ctl_output(product: &Product<'_>, package: &Path, args: &[&std::ffi::OsStr]) -> io::Result<String> {
    let program = package.join(product.ctl);
    let out = Command::new(&program).args(args).stderr(std::process::Stdio::inherit()).output().map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", program.display())))?;
    if !out.status.success() { return Err(io::Error::other(format!("{} {}: {}", program.display(), args.first().map(|a| a.to_string_lossy()).unwrap_or_default(), out.status))) }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn dist(product: &Product<'_>, tree: &Tree<'_>, args: &[String]) -> Result<(), String> {
    let found = flags(args, &["out", "target"])?;
    let out: Option<PathBuf> = found.get("out").map(PathBuf::from);
    let triple = found.get("target").map(String::as_str);
    let fail = |e: io::Error| e.to_string();
    let root = tree.root.canonicalize().map_err(fail)?;
    let out = match out {
        Some(p) if p.is_relative() => std::env::current_dir().map_err(fail)?.join(p),
        Some(p) => p,
        None => root.join("target/dist"),
    };
    let told = release_identity(product, &root)?;
    let version = tree_version(&fs::read_to_string(root.join("Cargo.toml")).map_err(fail)?).ok_or("Cargo.toml has no [workspace.package] version or [package] version")?;
    let time: u64 = told.iter().find(|(name, _)| *name == "RUSTAM_BUILD_COMMIT_TIME").and_then(|(_, t)| t.parse().ok()).ok_or("the commit time is not a number")?;
    let target = root.join("target/dist-build");
    build(product, &root, &target, triple, &told).map_err(fail)?;
    let package = target.join("package");
    stage(product, &built_dir(&target, triple), &root.join("dist"), &package).map_err(fail)?;
    let sealed = ctl_output(product, &package, &["package".as_ref(), package.as_os_str()]).map_err(fail)?;
    let id = sealed.lines().last().unwrap_or_default().trim();
    if id != version { return Err(format!("the package's id is {id:?} but the workspace version is {version:?}")) }
    let platform = ctl_output(product, &package, &["platform".as_ref()]).map_err(fail)?;
    fs::create_dir_all(&out).map_err(fail)?;
    let name = format!("{}-{version}-{platform}.tar.gz", product.name);
    let archive = out.join(&name);
    let unpacked = write_archive(product, &package, time, io::BufWriter::new(fs::File::create(&archive).map_err(fail)?)).map_err(fail)?;
    let (size, sha256) = size_and_sha256(&archive).map_err(fail)?;
    let description = out.join(format!("{}-{version}-{platform}.json", product.name));
    let json = serde_json::json!({ "platform": platform, "version": version, "file": name, "size": size, "sha256": sha256, "unpacked": unpacked });
    fs::write(&description, format!("{}\n", serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?)).map_err(fail)?;
    println!("{}\n{}\nsize {size}\nsha256 {sha256}", archive.display(), description.display());
    Ok(())
}

/// The variable that gives the key's password without asking (for tests and for a stand).
const PASSWORD_VARIABLE: &str = "RUSTAM_RELEASE_KEY_PASSWORD";
/// A password shorter than this is refused: the crate's key derivation is fast (55 ms a try), so the file is only as
/// strong as the password.
const PASSWORD_MIN: usize = 16;
/// The flags of a command: every `--name value` pair; a flag outside `allowed`, a flag without a value or a repeated
/// flag is an error.
fn flags(args: &[String], allowed: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut found = BTreeMap::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let name = arg.strip_prefix("--").filter(|n| allowed.contains(n)).ok_or_else(|| format!("unknown argument: {arg}"))?;
        let value = it.next().ok_or_else(|| format!("{arg} needs a value"))?;
        if found.insert(name.to_string(), value.clone()).is_some() { return Err(format!("{arg} is given twice")) }
    }
    Ok(found)
}

fn required(found: &BTreeMap<String, String>, name: &str) -> Result<String, String> {
    found.get(name).cloned().ok_or_else(|| format!("--{name} is required"))
}

/// A password is long enough to protect a key file.
fn check_password(password: &str) -> Result<(), String> {
    if password.chars().count() >= PASSWORD_MIN { return Ok(()) }
    Err(format!(
        "the password has fewer than {PASSWORD_MIN} characters: the key file is only as strong as its password (its key derivation is fast, \
         55 ms a try), so it has to be long: four or more random words"
    ))
}

/// The password for a new key: from `RUSTAM_RELEASE_KEY_PASSWORD`, or asked twice (`ask` shows the prompt and reads
/// without echo). The two must match; the length rule holds either way.
fn new_password(from_env: Option<String>, ask: &mut dyn FnMut(&str) -> io::Result<String>) -> Result<String, String> {
    let password = match from_env {
        Some(password) => password,
        None => {
            let first = ask("New password for the release key: ").map_err(|e| format!("the password could not be read: {e}"))?;
            check_password(&first)?;
            let again = ask("The same password again: ").map_err(|e| format!("the password could not be read: {e}"))?;
            if first != again { return Err("the two passwords differ".into()) }
            first
        }
    };
    check_password(&password)?;
    Ok(password)
}

/// Makes the key pair, writes the encrypted secret key to `out` (a new file, mode 0600; an existing file is never
/// touched) and returns the public key as one base64 line.
fn keygen_to(product: &Product<'_>, out: &Path, password: &str) -> Result<String, String> {
    check_password(password)?;
    if fs::symlink_metadata(out).is_ok() { return Err(format!("{} exists already: a key file is never overwritten", out.display())) }
    let pair = minisign::KeyPair::generate_encrypted_keypair(Some(password.to_string())).map_err(|e| format!("the key could not be made: {e}"))?;
    let text = pair.sk.to_box(Some(&format!("{} release key", product.name))).map_err(|e| format!("the key could not be stored: {e}"))?.into_string();
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) { fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))? }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out).map_err(|e| format!("{}: {e}", out.display()))?;
    file.write_all(text.as_bytes()).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(pair.pk.to_base64())
}

/// `xtask keygen --out FILE`. The two-key routine: the RELEASE key is made on this machine (its secret file stays here,
/// protected by the password asked at each signing); the SPARE key is made the same way with `--out` on a removable
/// drive that is kept off this machine, and its public line goes into `keys.txt` too, so a lost or stolen release key
/// can be replaced by a build signed with the spare.
fn keygen(product: &Product<'_>, args: &[String]) -> Result<(), String> {
    let found = flags(args, &["out"])?;
    let out = PathBuf::from(required(&found, "out")?);
    // asked before the password is: `keygen_to` still decides with `create_new`
    if fs::symlink_metadata(&out).is_ok() { return Err(format!("{} exists already: a key file is never overwritten", out.display())) }
    let password = new_password(std::env::var(PASSWORD_VARIABLE).ok(), &mut |prompt| rpassword::prompt_password(prompt))?;
    let public = keygen_to(product, &out, &password)?;
    // The public line also lies beside the secret file, so it is taken from there and not retyped.
    let mut beside = out.clone().into_os_string();
    beside.push(".pub");
    let beside = PathBuf::from(beside);
    fs::write(&beside, format!("{public}\n")).map_err(|e| format!("{}: {e}", beside.display()))?;
    println!("secret key: {}", out.display());
    println!("public key: {public}   (also in {})", beside.display());
    println!("Add this line to {}, commit, and every build from then on trusts releases signed with this key.", product.keys_file);
    Ok(())
}

/// Days since 1970-01-01 to the civil date `(year, month, day)` (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// `YYYY-MM-DD` of a Unix time, UTC.
fn date_of(unix_seconds: u64) -> String {
    let (year, month, day) = civil_from_days((unix_seconds / 86_400) as i64);
    format!("{year:04}-{month:02}-{day:02}")
}


/// What the signed manifest says about one archive, and the line shown to the releaser.
#[derive(Debug)]
struct Listed {
    platform: String,
    url: String,
    size: u64,
    sha256: String,
    unpacked: u64,
}

/// What `xtask manifest` is asked for.
struct Request {
    version: String,
    dir: PathBuf,
    key: PathBuf,
    notes_url: String,
    attaches_from: Option<String>,
    base_url: String,
    /// The address of every archive by its file name, when the addresses are not `<base_url>/<file>`: an archive
    /// that is not named here is then an error.
    urls: Option<BTreeMap<String, String>>,
}

/// The most the decompressed stream of an archive may hold, and the most `BUILD.json` may hold.
const ARCHIVE_LIMIT: u64 = 1 << 30;
const BUILD_JSON_LIMIT: u64 = 1 << 20;

/// Passes the bytes of `inner` on and fails once more than `left` have gone through.
struct Bounded<R> {
    inner: R,
    left: u64,
    what: &'static str,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let got = self.inner.read(buffer)?;
        match self.left.checked_sub(got as u64) {
            Some(left) => self.left = left,
            None => return Err(io::Error::other(format!("{} passes the limit", self.what))),
        }
        Ok(got)
    }
}

/// Opens the gzipped tar `archive` and requires that it is the release `version`: `BUILD.json` at the top level says
/// `build.version` is `version` and `build.release` is true; the regular files add up to `unpacked`; nothing in it is
/// but a regular file or a folder. Reading stops with an error past `archive_limit` bytes of decompressed stream or
/// `build_limit` bytes of `BUILD.json`.
fn inspect_archive(archive: &Path, version: &str, unpacked: u64, archive_limit: u64, build_limit: u64) -> Result<(), String> {
    let shown = archive.display();
    let file = fs::File::open(archive).map_err(|e| format!("{shown}: {e}"))?;
    let stream = Bounded { inner: flate2::read::GzDecoder::new(file), left: archive_limit, what: "the decompressed stream" };
    let mut tar = tar::Archive::new(stream);
    let (mut sum, mut build) = (0u64, None::<Vec<u8>>);
    for entry in tar.entries().map_err(|e| format!("{shown}: it is not a gzipped tar: {e}"))? {
        let entry = entry.map_err(|e| format!("{shown}: it cannot be read: {e}"))?;
        let name = entry.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "(a name that is not text)".into());
        match entry.header().entry_type() {
            tar::EntryType::Directory => continue,
            tar::EntryType::Regular => sum = sum.saturating_add(entry.size()),
            other => return Err(format!("{shown}: the entry {name:?} is neither a file nor a folder ({other:?})")),
        }
        if name == "BUILD.json" {
            if build.is_some() { return Err(format!("{shown}: it holds BUILD.json twice")) }
            let mut bytes = Vec::new();
            Bounded { inner: entry, left: build_limit, what: "BUILD.json" }.read_to_end(&mut bytes).map_err(|e| format!("{shown}: {e}"))?;
            build = Some(bytes);
        }
    }
    let build = build.ok_or_else(|| format!("{shown}: it has no BUILD.json at the top level"))?;
    let value: serde_json::Value = serde_json::from_slice(&build).map_err(|e| format!("{shown}: its BUILD.json is not JSON: {e}"))?;
    let found = value.pointer("/build/version").and_then(|v| v.as_str()).ok_or_else(|| format!("{shown}: its BUILD.json has no build.version text"))?;
    let release = value.pointer("/build/release").and_then(|v| v.as_bool()).ok_or_else(|| format!("{shown}: its BUILD.json has no build.release true or false"))?;
    if !release { return Err(format!("{shown} holds a developer build of {found}, not the release {version}")) }
    if found != version { return Err(format!("{shown} holds the release {found}, not the release {version}")) }
    if sum != unpacked { return Err(format!("{shown}: its files add up to {sum} bytes but the side file says unpacked is {unpacked}")) }
    Ok(())
}

/// The side files `rustam-<version>-*.json` of `dir`, each with the archive it names looked at: the archive has to be
/// there with exactly the size and the SHA-256 the side file says, and to hold the release it is named for (see
/// `inspect_archive`).
fn listed_artifacts(product: &Product<'_>, request: &Request) -> Result<Vec<Listed>, String> {
    let prefix = format!("{}-{}-", product.name, request.version);
    let mut sides: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(&request.dir).map_err(|e| format!("{}: {e}", request.dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with(&prefix) && name.ends_with(".json") { sides.push(path) }
    }
    sides.sort();
    if sides.is_empty() { return Err(format!("{} has no {prefix}*.json: run dist first", request.dir.display())) }
    let mut listed = Vec::new();
    for side in sides {
        let shown = side.display();
        let value: serde_json::Value = serde_json::from_str(&fs::read_to_string(&side).map_err(|e| format!("{shown}: {e}"))?).map_err(|e| format!("{shown}: {e}"))?;
        let text = |name: &str| value.get(name).and_then(|v| v.as_str()).map(str::to_string).ok_or_else(|| format!("{shown}: \"{name}\" is missing or not text"));
        let number = |name: &str| value.get(name).and_then(|v| v.as_u64()).ok_or_else(|| format!("{shown}: \"{name}\" is missing or not a number"));
        let (file, platform, sha256) = (text("file")?, text("platform")?, text("sha256")?);
        let (size, unpacked) = (number("size")?, number("unpacked")?);
        if text("version")? != request.version { return Err(format!("{shown}: it describes version {}, not {}", text("version")?, request.version)) }
        if file.contains('/') || file.is_empty() { return Err(format!("{shown}: the archive name {file:?} is not a plain file name")) }
        let archive = request.dir.join(&file);
        let (found_size, found_sha256) = size_and_sha256(&archive).map_err(|e| format!("{}: {e}", archive.display()))?;
        if found_size != size { return Err(format!("{}: it has {found_size} bytes but {shown} says {size}", archive.display())) }
        if found_sha256 != sha256 { return Err(format!("{}: its SHA-256 is {found_sha256} but {shown} says {sha256}", archive.display())) }
        inspect_archive(&archive, &request.version, unpacked, ARCHIVE_LIMIT, BUILD_JSON_LIMIT)?;
        let url = match &request.urls {
            None => format!("{}/{file}", request.base_url.trim_end_matches('/')),
            Some(urls) => urls.get(&file).cloned().ok_or_else(|| format!("{}: the release on GitHub has no address for it", archive.display()))?,
        };
        listed.push(Listed { platform, url, size, sha256, unpacked });
    }
    Ok(listed)
}

/// Signs the manifest of `request` with the key file (unlocked with `password`), proves the signature against the keys
/// of `keys_text` the way the program will, and only then writes `update.json` into the folder. Returns its path and
/// the artifacts it names.
fn sign_update(product: &Product<'_>, request: &Request, password: &str, keys_text: &str, date: &str) -> Result<(PathBuf, Vec<Listed>), String> {
    let listed = listed_artifacts(product, request)?;
    let mut artifacts = serde_json::Map::new();
    for item in &listed {
        let entry = serde_json::json!({ "url": item.url, "size": item.size, "sha256": item.sha256, "unpacked": item.unpacked });
        if artifacts.insert(item.platform.clone(), entry).is_some() { return Err(format!("two side files describe the platform {}", item.platform)) }
    }
    let mut manifest = serde_json::json!({
        "schema": 1, "channel": "stable", "version": request.version, "date": date,
        "notes_url": request.notes_url, "artifacts": artifacts,
    });
    if let Some(from) = &request.attaches_from { manifest["attaches_sessions_from"] = from.clone().into() }
    // serialised once: this string is what is signed and what goes into the file, byte for byte
    let manifest = manifest.to_string();
    let key_text = fs::read_to_string(&request.key).map_err(|e| format!("{}: {e}", request.key.display()))?;
    let secret = minisign::SecretKeyBox::from_string(&key_text)
        .and_then(|boxed| boxed.into_secret_key(Some(password.to_string())))
        .map_err(|e| format!("{}: {e}", request.key.display()))?;
    let trusted = format!("{} {} {date}", product.name, request.version);
    let signature = minisign::sign(None, &secret, io::Cursor::new(manifest.as_bytes()), Some(&trusted), Some(&format!("{} release signature", product.name)))
        .map_err(|e| format!("signing failed: {e}"))?
        .to_string();
    let decoded = minisign_verify::Signature::decode(&signature).map_err(|e| format!("the signature does not decode: {e}"))?;
    let trusted_key = keys_text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).any(|line| {
        minisign_verify::PublicKey::from_base64(line).is_ok_and(|key| key.verify(manifest.as_bytes(), &decoded, false).is_ok())
    });
    if !trusted_key { return Err(format!("this key is not one the program trusts: add its public key to {} first", product.keys_file)) }
    let path = request.dir.join("update.json");
    let file = serde_json::to_string_pretty(&serde_json::json!({ "manifest": manifest, "signature": signature })).map_err(|e| e.to_string())?;
    fs::write(&path, format!("{file}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((path, listed))
}


/// The password of the release key: from `RUSTAM_RELEASE_KEY_PASSWORD`, or asked at the terminal.
fn release_password() -> Result<String, String> {
    match std::env::var(PASSWORD_VARIABLE) {
        Ok(password) => Ok(password),
        Err(_) => rpassword::prompt_password("Password of the release key: ").map_err(|e| format!("the password could not be read: {e}")),
    }
}

fn unix_now() -> Result<u64, String> {
    Ok(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs())
}

/// What `manifest` and `publish` tell about the signed file.
fn print_signed(path: &Path, listed: Vec<Listed>) {
    println!("{}", path.display());
    for item in listed {
        println!("{}\n  url    {}\n  size   {}\n  sha256 {}", item.platform, item.url, item.size, item.sha256);
    }
}

/// `xtask manifest --version V --dir DIR --key FILE [--notes-url URL] [--attaches-from A.B.C] [--base-url URL]`.
fn manifest(product: &Product<'_>, tree: &Tree<'_>, args: &[String]) -> Result<(), String> {
    let found = flags(args, &["version", "dir", "key", "notes-url", "attaches-from", "base-url"])?;
    let version = required(&found, "version")?;
    release_version(&version)?;
    let root = tree.root.canonicalize().map_err(|e| e.to_string())?;
    let request = Request {
        dir: PathBuf::from(required(&found, "dir")?),
        key: PathBuf::from(required(&found, "key")?),
        notes_url: match found.get("notes-url") { Some(url) => url.clone(), None => format!("{}/releases/tag/v{version}", (tree.repository)()?) },
        base_url: match found.get("base-url") { Some(url) => url.clone(), None => format!("{}/releases/download/v{version}", (tree.repository)()?) },
        attaches_from: found.get("attaches-from").cloned(),
        urls: None,
        version,
    };
    if product.addresses == Addresses::Api && !found.contains_key("base-url") {
        return Err("this program's archives are addressed through GitHub's API, which only a release on GitHub gives: use publish, or name --base-url for a stand".into());
    }
    let password = release_password()?;
    let keys = fs::read_to_string(root.join(product.keys_file)).map_err(|e| format!("{}: {e}", product.keys_file))?;
    let (path, listed) = sign_update(product, &request, &password, &keys, &date_of(unix_now()?))?;
    print_signed(&path, listed);
    Ok(())
}

/// The one way the code talks to GitHub: `gh <args>`, its stdout when it succeeds, else what it said. Tests give
/// `publish_release` another one.
type Gh<'a> = &'a dyn Fn(&[&str]) -> Result<String, String>;
/// Runs the gate: `program`, the folder, the version; the exit code (-1 when a signal ended it).
type Gate<'a> = &'a dyn Fn(&str, &Path, &str) -> Result<i32, String>;

fn gh(args: &[&str]) -> Result<String, String> {
    let shown = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    let out = Command::new("gh").args(args).output().map_err(|e| format!("gh {shown}: gh could not be started: {e}"))?;
    if out.status.success() { return Ok(String::from_utf8_lossy(&out.stdout).into_owned()) }
    Err(format!("gh {shown} failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim()))
}

/// The program runs in `root`, gets the folder as its one argument and the version in `RUSTAM_GATE_VERSION`; its output
/// goes straight through.
fn run_gate(root: &Path, program: &str, dir: &Path, version: &str) -> Result<i32, String> {
    let status = Command::new(program).arg(dir).current_dir(root).env("RUSTAM_GATE_VERSION", version).status().map_err(|e| format!("{program}: {e}"))?;
    Ok(status.code().unwrap_or(-1))
}

/// What `xtask publish` is asked for, and what it signs with.
struct Publish {
    version: String,
    /// `OWNER/NAME`
    repo: String,
    dir: PathBuf,
    key: PathBuf,
    attaches_from: Option<String>,
    gate: Option<String>,
    password: String,
    /// The text of `keys.txt`.
    keys: String,
    date: String,
    /// The table of the tree's `Cargo.toml` that holds the version (`version_table`), for the last line's hint.
    version_at: &'static str,
}

/// A file this command writes into its folder: what `gh release download` brings, and `update.json`.
fn written_by_publish(product: &Product<'_>, name: &str, version: &str) -> bool {
    name == "update.json" || name.starts_with(&format!("{}-{version}-", product.name))
}

/// Makes the folder ready to be downloaded into: not there, or empty, or holding only files this command wrote before
/// (they are removed: `gh` does not overwrite, and the bytes must all be of this run). Anything else is refused, and
/// the refusal names what is there.
fn clear_publish_dir(product: &Product<'_>, dir: &Path, version: &str) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let (mut ours, mut foreign) = (Vec::new(), Vec::new());
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let is_file = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?.is_file();
        if is_file && written_by_publish(product, &name, version) { ours.push(path) } else { foreign.push(name) }
    }
    if !foreign.is_empty() {
        foreign.sort();
        return Err(format!("{} exists and holds what this command does not write ({}): nothing was downloaded; choose another --dir or clear it", dir.display(), foreign.join(", ")));
    }
    ours.sort();
    for path in &ours { fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))? }
    if !ours.is_empty() { eprintln!("xtask: {} had {} file(s) of an earlier publish; they are removed and downloaded again", dir.display(), ours.len()) }
    Ok(())
}

/// The draft is there, is still a draft and has an archive of the version.
fn check_draft(product: &Product<'_>, view: &str, version: &str) -> Result<(), String> {
    let tag = format!("v{version}");
    let value: serde_json::Value = serde_json::from_str(view).map_err(|e| format!("gh release view {tag}: its answer is not JSON: {e}"))?;
    let is_draft = value.get("isDraft").and_then(|v| v.as_bool()).ok_or_else(|| format!("gh release view {tag}: \"isDraft\" is missing"))?;
    if !is_draft { return Err(format!("{tag} is published already; a published release is never changed")) }
    let prefix = format!("{}-{version}-", product.name);
    let has_archive = value.get("assets").and_then(|v| v.as_array()).is_some_and(|assets| {
        assets.iter().filter_map(|a| a.get("name").and_then(|n| n.as_str())).any(|name| name.starts_with(&prefix) && name.ends_with(".tar.gz"))
    });
    if !has_archive { return Err(format!("the draft {tag} has no {prefix}*.tar.gz asset: the release workflow did not finish")) }
    Ok(())
}

/// The API address of every archive of the draft (`apiUrl` of `gh release view --json assets`), by file name. An
/// archive without one, or with one that is not an asset of this repository, is an error: it would be signed into the
/// update list and then be an address no program can read.
fn api_addresses(product: &Product<'_>, view: &str, repo: &str, version: &str) -> Result<BTreeMap<String, String>, String> {
    let tag = format!("v{version}");
    let value: serde_json::Value = serde_json::from_str(view).map_err(|e| format!("gh release view {tag}: its answer is not JSON: {e}"))?;
    let (prefix, expected) = (format!("{}-{version}-", product.name), format!("https://api.github.com/repos/{repo}/releases/assets/"));
    let mut found = BTreeMap::new();
    for asset in value.get("assets").and_then(|v| v.as_array()).into_iter().flatten() {
        let Some(name) = asset.get("name").and_then(|n| n.as_str()).filter(|name| name.starts_with(&prefix) && name.ends_with(".tar.gz")) else { continue };
        let url = asset.get("apiUrl").and_then(|u| u.as_str()).ok_or_else(|| format!("gh release view {tag}: the asset {name} has no \"apiUrl\""))?;
        let id = url.strip_prefix(&expected).ok_or_else(|| format!("gh release view {tag}: the asset {name} is at {url}, not under {expected}"))?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) { return Err(format!("gh release view {tag}: the asset {name} is at {url}, which names no asset number")) }
        found.insert(name.to_string(), url.to_string());
    }
    Ok(found)
}

/// Takes the draft `v<version>` to a published release: sign, gate, upload, publish (see the top of this file). A
/// failing step stops there, and its error says what is on GitHub.
fn publish_release(product: &Product<'_>, request: &Publish, gh: Gh, gate: Gate) -> Result<(), String> {
    let (version, repo) = (request.version.as_str(), request.repo.as_str());
    let tag = format!("v{version}");
    let dir = request.dir.to_string_lossy().into_owned();
    // 1. the draft
    let view = gh(&["release", "view", &tag, "--repo", repo, "--json", "isDraft,assets"]).map_err(|e| format!("there is no release {tag} to publish in {repo}: {e}"))?;
    check_draft(product, &view, version)?;
    // 2. the folder, made anew, and the archives into it
    clear_publish_dir(product, &request.dir, version)?;
    fs::create_dir_all(&request.dir).map_err(|e| format!("{}: {e}", request.dir.display()))?;
    let pattern = format!("{}-{version}-*", product.name);
    gh(&["release", "download", &tag, "--repo", repo, "--dir", &dir, "--pattern", &pattern]).map_err(|e| format!("the download of {tag} failed: {e}\nOn GitHub: the draft is as it was; nothing was changed"))?;
    // 3. sign: from here on the bytes that will be published are final
    let sign = Request {
        version: request.version.clone(),
        dir: request.dir.clone(),
        key: request.key.clone(),
        notes_url: format!("https://github.com/{repo}/releases/tag/{tag}"),
        attaches_from: request.attaches_from.clone(),
        base_url: format!("https://github.com/{repo}/releases/download/{tag}"),
        urls: match product.addresses {
            Addresses::Download => None,
            Addresses::Api => Some(api_addresses(product, &view, repo, version)?),
        },
    };
    let (update, listed) = sign_update(product, &sign, &request.password, &request.keys, &request.date).map_err(|e| format!("signing failed: {e}\nOn GitHub: the draft is as it was; nothing was changed"))?;
    print_signed(&update, listed);
    // 4. the gate
    if let Some(program) = &request.gate {
        let refusal = match gate(program, &request.dir, version) {
            Ok(0) => None,
            Ok(code) => Some(format!("the gate refused the release (exit {code})")),
            Err(e) => Some(format!("the gate could not be run ({e})")),
        };
        if let Some(refusal) = refusal {
            // a valid signature of a refused build must not stay in the folder
            return Err(match fs::remove_file(&update) {
                Ok(()) => format!("{refusal}: nothing was uploaded and the signed update.json was removed"),
                Err(e) => format!("{refusal}: nothing was uploaded, but the signed update.json could not be removed ({}: {e}): delete it by hand", update.display()),
            });
        }
    } else {
        eprintln!("xtask: no --gate: the release goes out without a gate");
    }
    // 5. upload (never over an asset that is there), then publish
    let update_path = update.to_string_lossy().into_owned();
    gh(&["release", "upload", &tag, &update_path, "--repo", repo])
        .map_err(|e| format!("the upload of update.json failed: {e}\nOn GitHub now: the draft {tag} without update.json, still a draft; nothing is published"))?;
    gh(&["release", "edit", &tag, "--repo", repo, "--draft=false", "--latest"]).map_err(|e| {
        format!("publishing {tag} failed: {e}\nOn GitHub now: update.json is uploaded and the release is still a draft; publish it by hand: gh release edit {tag} --repo {repo} --draft=false --latest")
    })?;
    // 6.
    println!("https://github.com/{repo}/releases/tag/{tag}");
    println!("{}", raise_hint(request.version_at, version));
    Ok(())
}

/// `xtask publish --version V --key FILE [--gate PROGRAM] [--attaches-from A.B.C] [--repo OWNER/NAME] [--dir DIR]`.
fn publish(product: &Product<'_>, tree: &Tree<'_>, args: &[String]) -> Result<(), String> {
    let found = flags(args, &["version", "key", "gate", "attaches-from", "repo", "dir"])?;
    let version = required(&found, "version")?;
    release_version(&version)?;
    if version.is_empty() || !version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err(format!("--version {version:?} is not a version (letters, digits, . and - only)"));
    }
    let root = tree.root.canonicalize().map_err(|e| e.to_string())?;
    let repo = match found.get("repo") {
        Some(repo) => repo.clone(),
        None => (tree.repository)()?.strip_prefix("https://github.com/").map(str::to_string).ok_or("the repository of feed.rs is not on github.com: give --repo")?,
    };
    if repo.split('/').count() != 2 || repo.split('/').any(|part| part.is_empty() || part.contains(char::is_whitespace)) {
        return Err(format!("--repo {repo:?} is not OWNER/NAME"));
    }
    let absolute = |p: PathBuf| if p.is_relative() { std::env::current_dir().map(|d| d.join(&p)).map_err(|e| e.to_string()) } else { Ok(p) };
    let dir = match found.get("dir") {
        Some(dir) => absolute(PathBuf::from(dir))?,
        None => root.join("target/publish").join(&version),
    };
    let request = Publish {
        key: absolute(PathBuf::from(required(&found, "key")?))?,
        attaches_from: found.get("attaches-from").cloned(),
        gate: found.get("gate").cloned(),
        password: release_password()?,
        keys: fs::read_to_string(root.join(product.keys_file)).map_err(|e| format!("{}: {e}", product.keys_file))?,
        date: date_of(unix_now()?),
        version_at: version_table(&fs::read_to_string(root.join("Cargo.toml")).map_err(|e| format!("Cargo.toml: {e}"))?),
        version,
        repo,
        dir,
    };
    publish_release(product, &request, &gh, &|program, dir, version| run_gate(&root, program, dir, version))
}

pub fn run(product: &Product<'_>, tree: &Tree<'_>, args: &[String]) -> ExitCode {
    let usage = usage(product);
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            print!("{usage}");
            ExitCode::SUCCESS
        }
        Some(name @ ("install" | "dist" | "keygen" | "manifest" | "publish")) => match match name {
            "dist" => dist(product, tree, &args[1..]),
            "keygen" => keygen(product, &args[1..]),
            "manifest" => manifest(product, tree, &args[1..]),
            "publish" => publish(product, tree, &args[1..]),
            _ => install(product, tree, &args[1..]),
        } {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("xtask: {msg}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprint!("{usage}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUSTAM: Product<'static> = Product {
        name: "rustam",
        binaries: &["rustam-session", "rustam-ctl", "rustam-work", "rustam"],
        packages: &["rustam", "rustam-ctl", "rustam-session"],
        ctl: "rustam-ctl",
        window: "rustam",
        desktop: true,
        icon_sizes: &[16, 24, 32, 48, 64, 128, 256, 512],
        files: &[],
        addresses: Addresses::Download,
        sources: &["crates", "vendor", "Cargo.toml", "Cargo.lock", ".cargo", "dist"],
        keys_file: "crates/rustam-update/src/keys.txt",
    };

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
        assert!(identity(&RUSTAM, &repo).is_empty());
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "first"]);
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let clean = identity(&RUSTAM, &repo);
        assert_eq!(clean, [("RUSTAM_BUILD_COMMIT", head.clone()), ("RUSTAM_BUILD_COMMIT_TIME", "1795953600".to_string())]);
        // a file outside the build's directories is not a change to the binaries
        fs::write(repo.join("notes.txt"), "changed").unwrap();
        assert_eq!(identity(&RUSTAM, &repo), clean);
        fs::write(repo.join("crates/a/lib.rs"), "two").unwrap();
        let dirty = identity(&RUSTAM, &repo);
        assert_eq!(dirty.len(), 3);
        assert_eq!(dirty[2], ("RUSTAM_BUILD_DIRTY", "1".to_string()));
        // a new file under crates/ is a change too
        run_git(&repo, &["checkout", "-q", "--", "crates/a/lib.rs"]);
        assert_eq!(identity(&RUSTAM, &repo), clean);
        fs::write(repo.join("crates/a/new.rs"), "x").unwrap();
        assert_eq!(identity(&RUSTAM, &repo).len(), 3);
        // not a repository
        let plain = tmp.0.join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(identity(&RUSTAM, &plain).is_empty());
    }

    /// A fake built directory and a fake `dist` in `tmp`.
    fn fixture(tmp: &Tmp) -> (PathBuf, PathBuf) {
        let built = tmp.0.join("built");
        let dist = tmp.0.join("dist");
        fs::create_dir_all(&built).unwrap();
        fs::create_dir_all(dist.join("icons")).unwrap();
        for name in RUSTAM.binaries {
            fs::write(built.join(name), format!("binary {name}")).unwrap();
        }
        for size in RUSTAM.icon_sizes {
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

    /// A service: one program, no launcher entry, no icons, a unit file as its own file.
    #[test]
    fn a_product_without_a_launcher_stages_its_programs_and_its_own_files() {
        let tmp = Tmp::new("stage-service");
        let (built, dist) = (tmp.0.join("built"), tmp.0.join("dist"));
        fs::create_dir_all(&built).unwrap();
        fs::create_dir_all(dist.join("units")).unwrap();
        fs::write(built.join("daemon"), "binary daemon").unwrap();
        fs::write(dist.join("units/daemon.service"), "[Service]\n").unwrap();
        let service = Product { name: "daemon", binaries: &["daemon"], packages: &["daemon"], ctl: "daemon", window: "daemon",
            desktop: false, icon_sizes: &[], files: &[("units/daemon.service", "share/systemd/user/daemon.service")], ..RUSTAM };
        let package = tmp.0.join("package");
        stage(&service, &built, &dist, &package).unwrap();
        assert_eq!(tree(&package), [
            ("daemon".to_string(), b"binary daemon".to_vec(), 0o755),
            ("share/systemd/user/daemon.service".to_string(), b"[Service]\n".to_vec(), 0o644),
        ]);
        // a file of the list that is missing is an error that names it
        fs::remove_file(dist.join("units/daemon.service")).unwrap();
        assert!(stage(&service, &built, &dist, &package).unwrap_err().to_string().contains("daemon.service"));
    }

    #[test]
    fn the_package_holds_the_programs_the_template_as_it_is_and_eight_icons() {
        let tmp = Tmp::new("stage");
        let (built, dist) = fixture(&tmp);
        let package = tmp.0.join("target/install/package");
        // an old package with a file that no longer belongs is gone
        fs::create_dir_all(package.join("share")).unwrap();
        fs::write(package.join("stale"), "old").unwrap();
        stage(&RUSTAM, &built, &dist, &package).unwrap();
        let mut expected: Vec<(String, Vec<u8>, u32)> = RUSTAM.binaries.iter().map(|n| (n.to_string(), format!("binary {n}").into_bytes(), 0o755)).collect();
        expected.push(("share/applications/rustam.desktop".into(), fs::read(dist.join("rustam.desktop")).unwrap(), 0o644));
        for size in RUSTAM.icon_sizes {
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
        stage(&RUSTAM, &built, &dist, &package).unwrap();
        let before = tree(&package);
        fs::remove_file(built.join("rustam-ctl")).unwrap();
        assert!(stage(&RUSTAM, &built, &dist, &package).unwrap_err().to_string().contains("rustam-ctl"));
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
    fn a_single_package_version_is_read_from_the_root_manifest() {
        assert_eq!(tree_version("[package]\nname = \"other\"\nversion = \"4.5.6\"\n").as_deref(), Some("4.5.6"));
    }

    #[test]
    fn the_hint_after_a_publish_names_the_table_the_version_is_in() {
        let workspace = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"1.2.3\"\n";
        let single = "[package]\nname = \"other\"\nversion = \"4.5.6\"\n";
        assert_eq!(raise_hint(version_table(workspace), "1.2.3"), "raise the version in Cargo.toml ([workspace.package]) to the next one, so developer builds sort above 1.2.3");
        assert_eq!(raise_hint(version_table(single), "4.5.6"), "raise the version in Cargo.toml ([package]) to the next one, so developer builds sort above 4.5.6");
        assert_eq!(version_table(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml")).unwrap()), "[workspace.package]", "this tree's own version is in [workspace.package]");
    }

    #[test]
    fn a_release_is_refused_without_a_commit_and_with_a_changed_tree() {
        let tmp = Tmp::new("release");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join("crates/a")).unwrap();
        fs::write(repo.join("crates/a/lib.rs"), "one").unwrap();
        run_git(&repo, &["init", "-q"]);
        assert!(release_identity(&RUSTAM, &repo).unwrap_err().contains("needs a commit"));
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "first"]);
        let told = release_identity(&RUSTAM, &repo).unwrap();
        assert_eq!(told.last(), Some(&("RUSTAM_BUILD_RELEASE", "1".to_string())));
        assert!(told.iter().any(|(name, value)| *name == "RUSTAM_BUILD_COMMIT_TIME" && value == "1795953600"));
        fs::write(repo.join("crates/a/lib.rs"), "two").unwrap();
        assert!(release_identity(&RUSTAM, &repo).unwrap_err().contains("commit first"));
        let plain = tmp.0.join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(release_identity(&RUSTAM, &plain).is_err());
    }

    fn archive_of(package: &Path, mtime: u64) -> (Vec<u8>, u64) {
        let mut bytes = Vec::new();
        let unpacked = write_archive(&RUSTAM, package, mtime, &mut bytes).unwrap();
        (bytes, unpacked)
    }

    #[test]
    fn the_archive_is_sorted_owned_by_nobody_and_the_same_bytes_every_time() {
        let tmp = Tmp::new("archive");
        let (built, dist) = fixture(&tmp);
        let package = tmp.0.join("package");
        stage(&RUSTAM, &built, &dist, &package).unwrap();
        fs::write(package.join("BUILD.json"), "{}").unwrap();
        let (first, unpacked) = archive_of(&package, 1795953600);
        // the whole package again, later: only the files' own times differ
        stage(&RUSTAM, &built, &dist, &package).unwrap();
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
            let program = RUSTAM.binaries.contains(&name.as_str());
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

    const PASSWORD: &str = "correct horse battery staple";

    /// A key pair in `dir` and its public line.
    fn make_key(dir: &Path, name: &str) -> (PathBuf, String) {
        let path = dir.join(name);
        let public = keygen_to(&RUSTAM, &path, PASSWORD).unwrap();
        (path, public)
    }

    /// A folder with one small real archive of the release and its side file per platform; the numbers are the real ones.
    fn release_dir(tmp: &Tmp, version: &str, platforms: &[&str]) -> PathBuf {
        let dir = tmp.0.join("release");
        write_release(&dir, version, platforms);
        dir
    }

    fn write_release(dir: &Path, version: &str, platforms: &[&str]) {
        fs::create_dir_all(dir).unwrap();
        for platform in platforms {
            let (bytes, unpacked) = real_archive(dir, version, true, true);
            write_side(dir, version, platform, &bytes, unpacked);
        }
    }

    /// A small real archive (made by `write_archive` from a staged folder next to `dir`): a `BUILD.json` saying
    /// `build_version` and `release` when `with_build`, and one more file. Its bytes and the sum of its file sizes.
    fn real_archive(dir: &Path, build_version: &str, release: bool, with_build: bool) -> (Vec<u8>, u64) {
        let stage = dir.parent().unwrap().join("stage");
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(stage.join("share")).unwrap();
        fs::write(stage.join("share/note.txt"), "a small file").unwrap();
        if with_build {
            let build = serde_json::json!({ "schema": 1, "build": { "version": build_version, "release": release }, "files": [] });
            fs::write(stage.join("BUILD.json"), build.to_string()).unwrap();
        }
        let mut bytes = Vec::new();
        let unpacked = write_archive(&RUSTAM, &stage, 1_700_000_000, &mut bytes).unwrap();
        fs::remove_dir_all(&stage).unwrap();
        (bytes, unpacked)
    }

    /// The archive file and its side file, with `unpacked` as given.
    fn write_side(dir: &Path, version: &str, platform: &str, bytes: &[u8], unpacked: u64) {
        let file = format!("rustam-{version}-{platform}.tar.gz");
        fs::write(dir.join(&file), bytes).unwrap();
        let (size, sha256) = size_and_sha256(&dir.join(&file)).unwrap();
        let side = serde_json::json!({ "platform": platform, "version": version, "file": file, "size": size, "sha256": sha256, "unpacked": unpacked });
        fs::write(dir.join(format!("rustam-{version}-{platform}.json")), side.to_string()).unwrap();
    }

    fn request(dir: &Path, key: &Path) -> Request {
        Request {
            version: "9.9.9".into(),
            dir: dir.into(),
            key: key.into(),
            notes_url: "https://example.test/notes".into(),
            attaches_from: Some("0.2.0".into()),
            base_url: "https://example.test/dl/".into(),
            urls: None,
        }
    }

    #[test]
    fn keygen_writes_a_private_new_file_and_prints_a_public_key() {
        let tmp = Tmp::new("keygen");
        let (path, public) = make_key(&tmp.0, "release.key");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        minisign_verify::PublicKey::from_base64(&public).unwrap();
        assert!(!public.contains('\n') && !public.contains(' '));
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(PASSWORD));
        minisign::SecretKeyBox::from_string(&text).unwrap().into_secret_key(Some(PASSWORD.into())).unwrap();
        // a second run on the same file fails and leaves it
        assert!(keygen_to(&RUSTAM, &path, PASSWORD).unwrap_err().contains("never overwritten"));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        // a missing folder is made
        keygen_to(&RUSTAM, &tmp.0.join("a/b/second.key"), PASSWORD).unwrap();
    }

    #[test]
    fn a_short_or_mismatching_password_makes_no_key() {
        let tmp = Tmp::new("keygen-password");
        let path = tmp.0.join("release.key");
        assert!(keygen_to(&RUSTAM, &path, "fifteen chars!!").unwrap_err().contains("fewer than 16"));
        assert!(!path.exists());
        assert!(keygen_to(&RUSTAM, &path, "sixteen chars!!!").is_ok());
        let mut replies = vec!["long enough password one", "long enough password two"].into_iter();
        let mut ask = |_: &str| Ok(replies.next().unwrap().to_string());
        assert!(new_password(None, &mut ask).unwrap_err().contains("differ"));
        let mut ask_same = |_: &str| Ok("long enough password".to_string());
        assert_eq!(new_password(None, &mut ask_same).unwrap(), "long enough password");
        let mut ask_short = |_: &str| Ok("short".to_string());
        assert!(new_password(None, &mut ask_short).unwrap_err().contains("fewer than 16"));
        let mut never = |_: &str| -> io::Result<String> { panic!("nothing is asked when the variable gives the password") };
        assert!(new_password(Some("short".into()), &mut never).unwrap_err().contains("fewer than 16"));
        assert_eq!(new_password(Some(PASSWORD.into()), &mut never).unwrap(), PASSWORD);
    }

    #[test]
    fn the_signed_file_verifies_and_says_what_the_archives_are() {
        let tmp = Tmp::new("manifest");
        let (key, public) = make_key(&tmp.0, "release.key");
        let dir = release_dir(&tmp, "9.9.9", &["x86_64-v3-linux-gnu", "aarch64-linux-gnu"]);
        let keys = format!("# test keys\n\n  {public}  \n");
        let (path, listed) = sign_update(&RUSTAM, &request(&dir, &key), PASSWORD, &keys, "2026-12-01").unwrap();
        assert_eq!(path, dir.join("update.json"));
        assert_eq!(listed.len(), 2);
        let file: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let text = file["manifest"].as_str().unwrap();
        let signature = minisign_verify::Signature::decode(file["signature"].as_str().unwrap()).unwrap();
        minisign_verify::PublicKey::from_base64(&public).unwrap().verify(text.as_bytes(), &signature, false).unwrap();
        assert_eq!(signature.trusted_comment(), "rustam 9.9.9 2026-12-01");
        let manifest: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!((manifest["schema"].as_u64(), manifest["channel"].as_str(), manifest["version"].as_str()), (Some(1), Some("stable"), Some("9.9.9")));
        assert_eq!((manifest["date"].as_str(), manifest["notes_url"].as_str(), manifest["attaches_sessions_from"].as_str()), (Some("2026-12-01"), Some("https://example.test/notes"), Some("0.2.0")));
        let artifacts = manifest["artifacts"].as_object().unwrap();
        assert_eq!(artifacts.len(), 2);
        for platform in ["x86_64-v3-linux-gnu", "aarch64-linux-gnu"] {
            let side: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join(format!("rustam-9.9.9-{platform}.json"))).unwrap()).unwrap();
            let one = &artifacts[platform];
            assert_eq!(one["url"], format!("https://example.test/dl/rustam-9.9.9-{platform}.tar.gz"));
            assert_eq!((&one["size"], &one["sha256"], &one["unpacked"]), (&side["size"], &side["sha256"], &side["unpacked"]));
        }
        // without the optional field the manifest does not carry it
        let mut plain = request(&dir, &key);
        plain.attaches_from = None;
        sign_update(&RUSTAM, &plain, PASSWORD, &keys, "2026-12-01").unwrap();
        let again: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!again["manifest"].as_str().unwrap().contains("attaches_sessions_from"));
    }

    /// Signing the folder `dir` of one archive must fail with `part` in the error and leave no `update.json`.
    fn refused_with(tmp: &Tmp, dir: &Path, part: &str) {
        let (key, public) = make_key(&tmp.0, "release.key");
        let error = sign_update(&RUSTAM, &request(dir, &key), PASSWORD, &public, "2026-12-01").unwrap_err();
        assert!(error.contains(part), "{error}");
        assert!(!dir.join("update.json").exists());
    }

    #[test]
    fn an_archive_that_is_not_the_release_it_is_named_for_is_not_signed() {
        // a developer build
        let tmp = Tmp::new("sign-dev");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        let (bytes, unpacked) = real_archive(&dir, "0.2.0", false, true);
        write_side(&dir, "9.9.9", "p", &bytes, unpacked);
        refused_with(&tmp, &dir, "rustam-9.9.9-p.tar.gz holds a developer build of 0.2.0, not the release 9.9.9");
        // another version's release
        let tmp = Tmp::new("sign-other");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        let (bytes, unpacked) = real_archive(&dir, "9.9.8", true, true);
        write_side(&dir, "9.9.9", "p", &bytes, unpacked);
        refused_with(&tmp, &dir, "holds the release 9.9.8, not the release 9.9.9");
        // a wrong unpacked size
        let tmp = Tmp::new("sign-unpacked");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        let (bytes, unpacked) = real_archive(&dir, "9.9.9", true, true);
        write_side(&dir, "9.9.9", "p", &bytes, unpacked + 1);
        refused_with(&tmp, &dir, &format!("its files add up to {unpacked} bytes but the side file says unpacked is {}", unpacked + 1));
        // no BUILD.json
        let tmp = Tmp::new("sign-nobuild");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        let (bytes, unpacked) = real_archive(&dir, "9.9.9", true, false);
        write_side(&dir, "9.9.9", "p", &bytes, unpacked);
        refused_with(&tmp, &dir, "no BUILD.json at the top level");
        // bytes that are not an archive at all
        let tmp = Tmp::new("sign-junk");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        write_side(&dir, "9.9.9", "p", b"archive bytes", 13);
        refused_with(&tmp, &dir, "tar.gz");
        // a BUILD.json that is not JSON, and one without the fields
        for (tag, content, part) in [("text", "not json", "is not JSON"), ("fields", "{\"build\":{}}", "no build.version")] {
            let tmp = Tmp::new(&format!("sign-build-{tag}"));
            let dir = tmp.0.join("release");
            fs::create_dir_all(&dir).unwrap();
            let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            tar.append_data(&mut header, "BUILD.json", content.as_bytes()).unwrap();
            let bytes = tar.into_inner().unwrap().finish().unwrap();
            write_side(&dir, "9.9.9", "p", &bytes, content.len() as u64);
            refused_with(&tmp, &dir, part);
        }
    }

    #[test]
    fn an_archive_with_a_link_in_it_is_not_signed() {
        let tmp = Tmp::new("sign-link");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        let build = r#"{"schema":1,"build":{"version":"9.9.9","release":true},"files":[]}"#;
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(build.len() as u64);
        tar.append_data(&mut header, "BUILD.json", build.as_bytes()).unwrap();
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        tar.append_link(&mut link, "share/escape", "/etc/passwd").unwrap();
        let bytes = tar.into_inner().unwrap().finish().unwrap();
        write_side(&dir, "9.9.9", "p", &bytes, build.len() as u64);
        refused_with(&tmp, &dir, "the entry \"share/escape\" is neither a file nor a folder");
    }

    #[test]
    fn an_archive_is_read_only_up_to_the_limits() {
        let tmp = Tmp::new("sign-limits");
        let dir = tmp.0.join("release");
        fs::create_dir_all(&dir).unwrap();
        let (bytes, unpacked) = real_archive(&dir, "9.9.9", true, true);
        write_side(&dir, "9.9.9", "p", &bytes, unpacked);
        let archive = dir.join("rustam-9.9.9-p.tar.gz");
        inspect_archive(&archive, "9.9.9", unpacked, ARCHIVE_LIMIT, BUILD_JSON_LIMIT).unwrap();
        let error = inspect_archive(&archive, "9.9.9", unpacked, 600, BUILD_JSON_LIMIT).unwrap_err();
        assert!(error.contains("the decompressed stream passes the limit"), "{error}");
        let error = inspect_archive(&archive, "9.9.9", unpacked, ARCHIVE_LIMIT, 10).unwrap_err();
        assert!(error.contains("BUILD.json passes the limit"), "{error}");
    }

    #[test]
    fn a_key_the_program_does_not_trust_writes_nothing() {
        let tmp = Tmp::new("manifest-untrusted");
        let (key, _) = make_key(&tmp.0, "release.key");
        let other = keygen_to(&RUSTAM, &tmp.0.join("other.key"), PASSWORD).unwrap();
        let dir = release_dir(&tmp, "9.9.9", &["p"]);
        for keys in [format!("{other}\n"), "# none\n".to_string(), "not a key\n".to_string()] {
            let error = sign_update(&RUSTAM, &request(&dir, &key), PASSWORD, &keys, "2026-12-01").unwrap_err();
            assert!(error.contains("not one the program trusts") && error.contains("keys.txt"), "{error}");
            assert!(!dir.join("update.json").exists());
        }
    }

    #[test]
    fn an_archive_that_was_not_looked_at_is_refused() {
        let tmp = Tmp::new("manifest-archive");
        let (key, public) = make_key(&tmp.0, "release.key");
        let dir = release_dir(&tmp, "9.9.9", &["p", "q"]);
        let run = || sign_update(&RUSTAM, &request(&dir, &key), PASSWORD, &public, "2026-12-01").map(|_| ());
        run().unwrap();
        fs::remove_file(dir.join("update.json")).unwrap();
        // the same size, another content: the hash differs
        let mut changed = fs::read(dir.join("rustam-9.9.9-q.tar.gz")).unwrap();
        changed[20] ^= 1;
        fs::write(dir.join("rustam-9.9.9-q.tar.gz"), changed).unwrap();
        let error = run().unwrap_err();
        assert!(error.contains("rustam-9.9.9-q.tar.gz") && error.contains("SHA-256"), "{error}");
        // another size
        fs::write(dir.join("rustam-9.9.9-q.tar.gz"), "short").unwrap();
        let error = run().unwrap_err();
        assert!(error.contains("rustam-9.9.9-q.tar.gz") && error.contains("bytes"), "{error}");
        // the archive is gone
        fs::remove_file(dir.join("rustam-9.9.9-q.tar.gz")).unwrap();
        assert!(run().unwrap_err().contains("rustam-9.9.9-q.tar.gz"));
        assert!(!dir.join("update.json").exists());
        // a side file of another version in a file named for this one
        let side = dir.join("rustam-9.9.9-p.json");
        fs::write(&side, fs::read_to_string(&side).unwrap().replace("9.9.9", "1.0.0")).unwrap();
        fs::remove_file(dir.join("rustam-9.9.9-q.json")).unwrap();
        assert!(run().unwrap_err().contains("describes version 1.0.0"));
    }

    #[test]
    fn no_side_files_and_a_wrong_password_are_errors() {
        let tmp = Tmp::new("manifest-none");
        let (key, public) = make_key(&tmp.0, "release.key");
        let empty = tmp.0.join("empty");
        fs::create_dir_all(&empty).unwrap();
        fs::write(empty.join("rustam-1.0.0-p.json"), "{}").unwrap();
        assert!(sign_update(&RUSTAM, &request(&empty, &key), PASSWORD, &public, "2026-12-01").unwrap_err().contains("no rustam-9.9.9-*.json"));
        let dir = release_dir(&tmp, "9.9.9", &["p"]);
        let error = sign_update(&RUSTAM, &request(&dir, &key), "a wrong password, long enough", &public, "2026-12-01").unwrap_err();
        assert!(error.contains("Wrong password"), "{error}");
        assert!(!dir.join("update.json").exists());
    }

    #[test]
    fn the_date_is_the_utc_day() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(951_782_400), "2000-02-29");
        assert_eq!(date_of(1_795_953_600), "2026-11-29");
        assert_eq!(date_of(1_796_000_000), "2026-11-30");
    }


    #[test]
    fn a_build_for_a_named_target_is_staged_from_its_triple() {
        let dir = Path::new("/w/target/dist-build");
        assert_eq!(built_dir(dir, None), Path::new("/w/target/dist-build/release"));
        assert_eq!(built_dir(dir, Some("aarch64-unknown-linux-gnu")), Path::new("/w/target/dist-build/aarch64-unknown-linux-gnu/release"));
    }
    #[test]
    fn flags_are_named_valued_and_known() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(flags(&args(&["--out", "x"]), &["out"]).unwrap()["out"], "x");
        assert!(flags(&args(&["--out"]), &["out"]).is_err());
        assert!(flags(&args(&["--other", "x"]), &["out"]).is_err());
        assert!(flags(&args(&["--out", "x", "--out", "y"]), &["out"]).is_err());
        assert!(flags(&args(&["x"]), &["out"]).is_err());
    }

    const DRAFT: &str = r#"{"isDraft":true,"assets":[{"name":"install.sh"},{"name":"rustam-9.9.9-p.tar.gz"},{"name":"rustam-9.9.9-p.json"}]}"#;

    /// A `gh` that records every call and plays the answers; its download writes the release into the folder it is given.
    struct FakeGh {
        calls: std::cell::RefCell<Vec<String>>,
        view: Result<String, String>,
        upload: Result<String, String>,
        edit: Result<String, String>,
    }

    impl FakeGh {
        fn new() -> Self {
            FakeGh { calls: Default::default(), view: Ok(DRAFT.into()), upload: Ok(String::new()), edit: Ok(String::new()) }
        }
        fn call(&self, args: &[&str]) -> Result<String, String> {
            self.calls.borrow_mut().push(args.join(" "));
            match &args[..2] {
                ["release", "view"] => self.view.clone(),
                ["release", "download"] => {
                    let dir = args[args.iter().position(|a| *a == "--dir").unwrap() + 1];
                    write_release(Path::new(dir), "9.9.9", &["p"]);
                    Ok(String::new())
                }
                ["release", "upload"] => self.upload.clone(),
                ["release", "edit"] => self.edit.clone(),
                other => panic!("an unexpected gh call: {other:?}"),
            }
        }
        fn verbs(&self) -> Vec<String> {
            self.calls.borrow().iter().map(|c| c.split(' ').take(2).collect::<Vec<_>>().join(" ")).collect()
        }
    }

    struct Stand {
        tmp: Tmp,
        request: Publish,
    }

    fn stand(tag: &str) -> Stand {
        let tmp = Tmp::new(tag);
        let (key, public) = make_key(&tmp.0, "release.key");
        let request = Publish {
            version: "9.9.9".into(),
            repo: "O/R".into(),
            dir: tmp.0.join("out"),
            key,
            attaches_from: Some("0.2.0".into()),
            gate: None,
            password: PASSWORD.into(),
            keys: public,
            date: "2026-12-01".into(),
            version_at: "[workspace.package]",
        };
        Stand { tmp, request }
    }

    fn no_gate(_: &str, _: &Path, _: &str) -> Result<i32, String> {
        panic!("no gate was asked for")
    }

    /// A private repository: the update list names each archive by its address in GitHub's API.
    #[test]
    fn a_product_addressed_through_the_api_signs_the_assets_api_addresses() {
        const PRIVATE: Product<'static> = Product { addresses: Addresses::Api, ..RUSTAM };
        let asset = |name: &str, url: &str| format!(r#"{{"name":"{name}","apiUrl":"{url}"}}"#);
        let view = |assets: &[String]| format!(r#"{{"isDraft":true,"assets":[{}]}}"#, assets.join(","));
        let good = "https://api.github.com/repos/O/R/releases/assets/123";
        let run = |view: String| {
            let stand = stand("publish-api");
            let mut fake = FakeGh::new();
            fake.view = Ok(view);
            let result = publish_release(&PRIVATE, &stand.request, &|a| fake.call(a), &no_gate);
            let manifest = fs::read_to_string(stand.request.dir.join("update.json")).ok().map(|text| {
                let file: serde_json::Value = serde_json::from_str(&text).unwrap();
                serde_json::from_str::<serde_json::Value>(file["manifest"].as_str().unwrap()).unwrap()
            });
            (result, manifest, fake.verbs())
        };
        let (result, manifest, verbs) = run(view(&[asset("install.sh", "https://api.github.com/repos/O/R/releases/assets/1"), asset("rustam-9.9.9-p.tar.gz", good), asset("rustam-9.9.9-p.json", "https://api.github.com/repos/O/R/releases/assets/124")]));
        result.unwrap();
        let manifest = manifest.unwrap();
        assert_eq!(manifest["artifacts"]["p"]["url"], good);
        assert_eq!(manifest["notes_url"], "https://github.com/O/R/releases/tag/v9.9.9");
        assert_eq!(verbs, ["release view", "release download", "release upload", "release edit"]);
        // an address that is not an asset of this repository, or no address at all: nothing is signed or uploaded
        for bad in [
            asset("rustam-9.9.9-p.tar.gz", "https://api.github.com/repos/O/OTHER/releases/assets/123"),
            asset("rustam-9.9.9-p.tar.gz", "https://api.github.com/repos/O/R/releases/assets/12x"),
            asset("rustam-9.9.9-p.tar.gz", "https://api.github.com/repos/O/R/releases/assets/"),
            r#"{"name":"rustam-9.9.9-p.tar.gz"}"#.to_string(),
        ] {
            let (result, manifest, verbs) = run(view(std::slice::from_ref(&bad)));
            assert!(result.is_err(), "{bad}");
            assert!(manifest.is_none(), "{bad}: nothing is signed");
            assert!(!verbs.contains(&"release upload".to_string()), "{bad}");
        }
    }

    #[test]
    fn a_draft_goes_out_signed_through_the_gate_in_this_order() {
        let mut stand = stand("publish-good");
        stand.request.gate = Some("./the-gate".into());
        let dir = stand.request.dir.clone();
        let fake = FakeGh::new();
        let gate_calls = std::cell::RefCell::new(Vec::new());
        publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &|program, folder, version| {
            // the bytes are final by the time the gate looks
            assert!(folder.join("update.json").exists());
            gate_calls.borrow_mut().push((program.to_string(), folder.to_path_buf(), version.to_string()));
            Ok(0)
        })
        .unwrap();
        let d = dir.display();
        assert_eq!(
            *fake.calls.borrow(),
            [
                "release view v9.9.9 --repo O/R --json isDraft,assets".to_string(),
                format!("release download v9.9.9 --repo O/R --dir {d} --pattern rustam-9.9.9-*"),
                format!("release upload v9.9.9 {d}/update.json --repo O/R"),
                "release edit v9.9.9 --repo O/R --draft=false --latest".to_string(),
            ]
        );
        assert_eq!(*gate_calls.borrow(), [("./the-gate".to_string(), dir.clone(), "9.9.9".to_string())]);
        let file: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("update.json")).unwrap()).unwrap();
        let text = file["manifest"].as_str().unwrap();
        let signature = minisign_verify::Signature::decode(file["signature"].as_str().unwrap()).unwrap();
        minisign_verify::PublicKey::from_base64(&stand.request.keys).unwrap().verify(text.as_bytes(), &signature, false).unwrap();
        let manifest: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(manifest["notes_url"], "https://github.com/O/R/releases/tag/v9.9.9");
        assert_eq!(manifest["artifacts"]["p"]["url"], "https://github.com/O/R/releases/download/v9.9.9/rustam-9.9.9-p.tar.gz");
        assert_eq!(manifest["attaches_sessions_from"], "0.2.0");
    }

    #[test]
    fn a_release_that_is_published_missing_or_without_an_archive_is_refused_before_a_download() {
        let stand = stand("publish-refused");
        let run = |fake: &FakeGh| publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &no_gate).unwrap_err();
        let mut fake = FakeGh::new();
        fake.view = Ok(r#"{"isDraft":false,"assets":[{"name":"rustam-9.9.9-p.tar.gz"}]}"#.into());
        assert!(run(&fake).contains("v9.9.9 is published already; a published release is never changed"));
        assert_eq!(fake.verbs(), ["release view"]);
        let mut fake = FakeGh::new();
        fake.view = Err("release not found".into());
        assert!(run(&fake).contains("release not found"));
        assert_eq!(fake.verbs(), ["release view"]);
        let mut fake = FakeGh::new();
        fake.view = Ok(r#"{"isDraft":true,"assets":[{"name":"install.sh"},{"name":"rustam-9.9.8-p.tar.gz"},{"name":"rustam-9.9.9-p.json"}]}"#.into());
        assert!(run(&fake).contains("no rustam-9.9.9-*.tar.gz asset"));
        assert_eq!(fake.verbs(), ["release view"]);
        assert!(!stand.request.dir.exists());
    }

    #[test]
    fn a_gate_that_refuses_stops_before_the_upload_and_removes_the_signed_file() {
        let mut stand = stand("publish-gate");
        stand.request.gate = Some("gate".into());
        let fake = FakeGh::new();
        let error = publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &|_, _, _| Ok(3)).unwrap_err();
        assert!(error.contains("the gate refused the release (exit 3): nothing was uploaded and the signed update.json was removed"), "{error}");
        assert_eq!(fake.verbs(), ["release view", "release download"]);
        assert!(!stand.request.dir.join("update.json").exists());
        assert!(stand.request.dir.join("rustam-9.9.9-p.tar.gz").exists(), "the archives stay");
        // a gate that cannot start is a refusal too
        let fake = FakeGh::new();
        let error = publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &|_, _, _| Err("no such program".into())).unwrap_err();
        assert!(error.contains("no such program") && error.contains("nothing was uploaded and the signed update.json was removed"), "{error}");
        assert_eq!(fake.verbs(), ["release view", "release download"]);
        assert!(!stand.request.dir.join("update.json").exists());
    }

    #[test]
    fn a_failed_upload_or_publish_says_what_is_on_github() {
        let stand = stand("publish-late");
        let mut fake = FakeGh::new();
        fake.upload = Err("network down".into());
        let error = publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &no_gate).unwrap_err();
        assert!(error.contains("network down") && error.contains("without update.json, still a draft"), "{error}");
        assert_eq!(fake.verbs(), ["release view", "release download", "release upload"]);
        // the folder holds only what the command wrote, so it is ready again
        let mut fake = FakeGh::new();
        fake.edit = Err("forbidden".into());
        let error = publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &no_gate).unwrap_err();
        assert!(error.contains("update.json is uploaded and the release is still a draft") && error.contains("forbidden"), "{error}");
        assert_eq!(fake.verbs(), ["release view", "release download", "release upload", "release edit"]);
    }

    #[test]
    fn a_wrong_key_password_uploads_nothing() {
        let mut stand = stand("publish-password");
        stand.request.password = "a wrong password, long enough".into();
        let fake = FakeGh::new();
        let error = publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &no_gate).unwrap_err();
        assert!(error.contains("Wrong password"), "{error}");
        assert_eq!(fake.verbs(), ["release view", "release download"]);
        assert!(!stand.request.dir.join("update.json").exists());
    }

    #[test]
    fn a_folder_with_a_foreign_file_is_refused_and_one_of_this_command_is_made_anew() {
        let stand = stand("publish-dir");
        fs::create_dir_all(&stand.request.dir).unwrap();
        fs::write(stand.request.dir.join("notes.txt"), "mine").unwrap();
        fs::write(stand.request.dir.join("rustam-9.9.9-old.json"), "{}").unwrap();
        let fake = FakeGh::new();
        let error = publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &no_gate).unwrap_err();
        assert!(error.contains("notes.txt") && error.contains("nothing was downloaded"), "{error}");
        assert_eq!(fake.verbs(), ["release view"]);
        assert!(stand.request.dir.join("rustam-9.9.9-old.json").exists(), "nothing is removed from a refused folder");
        // a folder that holds only what an earlier run wrote is cleared and filled again
        fs::remove_file(stand.request.dir.join("notes.txt")).unwrap();
        fs::write(stand.request.dir.join("update.json"), "stale").unwrap();
        let fake = FakeGh::new();
        publish_release(&RUSTAM, &stand.request, &|a| fake.call(a), &no_gate).unwrap();
        assert!(!stand.request.dir.join("rustam-9.9.9-old.json").exists());
        assert_ne!(fs::read_to_string(stand.request.dir.join("update.json")).unwrap(), "stale");
        assert_eq!(stand.tmp.0.join("out"), stand.request.dir);
    }
}
