//! The Claude Code plugin whose hook handlers call `rustam-ctl event`. Its files are templates inside this
//! binary and are written to `$XDG_RUNTIME_DIR/rustam/plugin/<build id or contract number>/` when missing or different.

use std::{fs, io::{self, Write}, path::{Path, PathBuf}};

const PLUGIN_JSON: &str = include_str!("../../rustam-ctl/plugin/plugin.json");
const HOOKS_TEMPLATE: &str = include_str!("../../rustam-ctl/plugin/hooks.json");

/// The directory of the plugin for this runtime directory and this `rustam-ctl`. An installed build
/// (`…/versions/<id>/rustam-ctl`) has a directory of its own named by its id, so two builds never write each
/// other's `hooks.json` and a session keeps calling the build it was started by; any other `rustam-ctl` shares
/// the directory of its contract number.
pub fn plugin_root(runtime: &Path, ctl: &Path) -> PathBuf {
    let plugins = runtime.join("rustam").join("plugin");
    let installed = ctl.parent().filter(|dir| dir.parent().and_then(Path::file_name).is_some_and(|n| n == "versions")).and_then(Path::file_name);
    match installed {
        Some(id) => plugins.join(id),
        None => plugins.join(rustam_proto::PROTO.to_string()),
    }
}

/// The builds `ids` were removed from the install (`collect`): their plugin folders under `runtime` go with them. A session
/// that runs keeps its build in the install, so no running session uses one of them. A folder that is not there is no
/// error; the first failure is returned, after every folder was tried.
pub fn forget_under(runtime: &Path, ids: &[String]) -> Result<(), String> {
    let plugins = runtime.join("rustam").join("plugin");
    let mut first = Ok(());
    for id in ids.iter().filter(|id| !id.is_empty() && !id.starts_with('.') && !id.contains('/')) {
        let dir = plugins.join(id);
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound && first.is_ok() => first = Err(format!("{}: {e}", dir.display())),
            _ => {}
        }
    }
    first
}

/// `forget_under` the runtime folder of this session (`XDG_RUNTIME_DIR`; none set: no plugin folder was ever made).
pub fn forget(ids: &[String]) -> Result<(), String> {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(runtime) if !ids.is_empty() => forget_under(Path::new(&runtime), ids),
        _ => Ok(()),
    }
}

/// `hooks.json` with the absolute path of `rustam-ctl` in every handler.
fn hooks_json(ctl: &Path) -> Result<String, String> {
    let path = ctl.to_str().ok_or("rustam-ctl path is not UTF-8")?;
    let quoted = serde_json::to_string(path).map_err(|e| e.to_string())?;
    Ok(HOOKS_TEMPLATE.replace("@CTL@", &quoted))
}

fn write_if_different(path: &Path, content: &str) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|current| current == content) {
        return Ok(());
    }
    let parent = path.parent().ok_or_else(|| io::Error::other("plugin file has no directory"))?;
    fs::create_dir_all(parent)?;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp{}", std::process::id()));
    let temporary = parent.join(name);
    let result = (|| {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        // The rename is an entry of the directory: until the directory is synced a power cut may lose it.
        fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        // Own temporary file under its exact name; a failed cleanup does not replace the real error.
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Creates or refreshes the plugin under `root`; a second call with the same inputs writes nothing.
pub fn ensure(root: &Path, ctl: &Path) -> Result<(), String> {
    let files = [
        (root.join(".claude-plugin").join("plugin.json"), PLUGIN_JSON.to_owned()),
        (root.join("hooks").join("hooks.json"), hooks_json(ctl)?),
    ];
    for (path, content) in files {
        write_if_different(&path, &content).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// The plugin of the running `rustam-ctl`, ready to be passed to `claude --plugin-dir`.
pub fn plugin_dir() -> Result<PathBuf, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let ctl = crate::sibling_binary("rustam-ctl")?;
    let root = plugin_root(Path::new(&runtime), &ctl);
    ensure(&root, &ctl)?;
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn plugin_is_created_once_and_has_absolute_handlers() {
        let runtime = rustam_testdir::TestDir::new("plugin", "created");
        let ctl = Path::new("/opt/rustam/bin/rustam-ctl");
        let root = plugin_root(&runtime, ctl);
        ensure(&root, ctl).unwrap();
        let hooks_path = root.join("hooks/hooks.json");
        let manifest_path = root.join(".claude-plugin/plugin.json");
        let stamp = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
        let (hooks_time, manifest_time) = (stamp(&hooks_path), stamp(&manifest_path));
        std::thread::sleep(Duration::from_millis(20));
        ensure(&root, ctl).unwrap();
        assert_eq!(stamp(&hooks_path), hooks_time);
        assert_eq!(stamp(&manifest_path), manifest_time);

        let hooks: serde_json::Value = serde_json::from_str(&fs::read_to_string(&hooks_path).unwrap()).unwrap();
        let events = hooks["hooks"].as_object().unwrap();
        let mut names: Vec<&str> = events.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["PostToolUse", "SessionEnd", "SessionStart", "Stop", "SubagentStart", "SubagentStop", "UserPromptSubmit"]);
        for (name, groups) in events {
            let handler = &groups[0]["hooks"][0];
            assert_eq!(handler["type"], "command");
            assert_eq!(handler["command"], "/opt/rustam/bin/rustam-ctl");
            assert_eq!(handler["args"], serde_json::json!(["event", name]));
            assert!(handler.get("async").is_none());
        }
        assert_eq!(events["PostToolUse"][0]["matcher"], "Agent");
        let manifest: serde_json::Value = serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["name"], "rustam");

        // Another binary path rewrites the handlers.
        ensure(&root, Path::new("/other/rustam-ctl")).unwrap();
        assert!(fs::read_to_string(&hooks_path).unwrap().contains("/other/rustam-ctl"));
    }

    #[test]
    fn each_installed_build_has_a_plugin_directory_of_its_own() {
        let runtime = Path::new("/run/user/1000");
        let proto = rustam_proto::PROTO.to_string();
        let a = plugin_root(runtime, Path::new("/home/u/.local/share/rustam/versions/0.1.0-dev.aaaaaaaaaaaa/rustam-ctl"));
        let b = plugin_root(runtime, Path::new("/home/u/.local/share/rustam/versions/0.1.0/rustam-ctl"));
        assert_eq!(a, Path::new("/run/user/1000/rustam/plugin/0.1.0-dev.aaaaaaaaaaaa"));
        assert_eq!(b, Path::new("/run/user/1000/rustam/plugin/0.1.0"));
        // anything else keeps the directory of the contract number
        let flat = Path::new("/run/user/1000/rustam/plugin").join(&proto);
        assert_eq!(plugin_root(runtime, Path::new("/home/u/.local/bin/rustam-ctl")), flat);
        assert_eq!(plugin_root(runtime, Path::new("/x/target/release/rustam-ctl")), flat);
        assert_eq!(plugin_root(runtime, Path::new("/x/versions/rustam-ctl")), flat, "versions itself is not a build");
        assert_eq!(plugin_root(runtime, Path::new("rustam-ctl")), flat);
    }

    #[test]
    fn the_plugin_folder_of_a_removed_build_goes_with_it_and_no_other() {
        let runtime = rustam_testdir::TestDir::new("plugin", "forget");
        let installed = |id: &str| runtime.join("rustam/versions").join(id).join("rustam-ctl");
        for id in ["0.2.0", "0.2.1"] { ensure(&plugin_root(&runtime, &installed(id)), &installed(id)).unwrap(); }
        let flat = plugin_root(&runtime, Path::new("/x/target/debug/rustam-ctl"));
        ensure(&flat, Path::new("/x/target/debug/rustam-ctl")).unwrap();
        forget_under(&runtime, &["0.2.0".to_owned(), "0.1.9".to_owned(), "..".to_owned()]).unwrap();
        let plugins = runtime.join("rustam/plugin");
        assert!(!plugins.join("0.2.0").exists());
        assert!(plugins.join("0.2.1/hooks/hooks.json").is_file() && flat.join("hooks/hooks.json").is_file());
        assert!(plugins.is_dir(), "a name that is no build id reaches nothing");
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let dir = rustam_testdir::TestDir::new("plugin", "failed");
        // A directory in place of the file: the rename fails.
        let target = dir.join("hooks.json");
        fs::create_dir_all(&target).unwrap();
        let result = write_if_different(&target, "{}");
        let temporary = dir.join(format!("hooks.json.tmp{}", std::process::id()));
        let left = temporary.exists();
        assert!(result.is_err());
        assert!(!left, "the temporary file stayed behind");
    }
    #[test]
    fn a_written_file_is_in_place_and_alone() {
        let dir = rustam_testdir::TestDir::new("plugin", "ok");
        let target = dir.join("plugin.json");
        write_if_different(&target, "{\"a\":1}").unwrap();
        let content = fs::read_to_string(&target).unwrap();
        let entries = fs::read_dir(&dir).unwrap().count();
        assert_eq!((content.as_str(), entries), ("{\"a\":1}", 1));
    }
}
