//! The Claude Code plugin whose hook handlers call `rustam-ctl event`. Its files are templates inside this
//! binary and are written to `$XDG_RUNTIME_DIR/rustam/plugin/<contract number>/` when missing or different.

use std::{fs, io, path::{Path, PathBuf}};

const PLUGIN_JSON: &str = include_str!("../../rustam-ctl/plugin/plugin.json");
const HOOKS_TEMPLATE: &str = include_str!("../../rustam-ctl/plugin/hooks.json");

/// The directory of the plugin for this runtime directory and this contract number.
pub fn plugin_root(runtime: &Path) -> PathBuf {
    runtime.join("rustam").join("plugin").join(rustam_proto::PROTO.to_string())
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
    fs::write(&temporary, content)?;
    fs::rename(&temporary, path)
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
    let root = plugin_root(Path::new(&runtime));
    let ctl = crate::sibling_binary("rustam-ctl")?;
    ensure(&root, &ctl)?;
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn plugin_is_created_once_and_has_absolute_handlers() {
        let runtime = std::env::temp_dir().join(format!("rustam-s7-plugin-{}", std::process::id()));
        let root = plugin_root(&runtime);
        let ctl = Path::new("/opt/rustam/bin/rustam-ctl");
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
        fs::remove_file(&hooks_path).unwrap();
        fs::remove_file(&manifest_path).unwrap();
        fs::remove_dir(root.join("hooks")).unwrap();
        fs::remove_dir(root.join(".claude-plugin")).unwrap();
        fs::remove_dir(&root).unwrap();
        fs::remove_dir(root.parent().unwrap()).unwrap();
        fs::remove_dir(root.parent().unwrap().parent().unwrap()).unwrap();
        fs::remove_dir(&runtime).unwrap();
    }
}
