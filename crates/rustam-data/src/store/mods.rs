//! Claude Code plugins that the hub ships and starts its `claude` with (`--plugin-dir`).
//!
//! input-redo: redo for the prompt box. Claude Code has an undo of the draft (`chat:undo`) and no redo (2.1.322: its
//! input buffer is `{ pushToBuffer, undo, canUndo, clearBuffer }`); its plugin API sees every edit and every undo of
//! the box and may answer an edit with another text, so the plugin keeps what the undos took away and gives it back
//! on REDO_KEY. The source is `data/mods/input-redo/`; the files are part of this program and are written to the
//! hub's data folder, so the plugin a claude loads is always the one this build was made with.
use std::{fs, io, path::PathBuf};

/// What the hub sends for Ctrl+Shift+Z to a claude started with input-redo. Ctrl+Shift+Z itself cannot be sent:
/// Claude Code reads every Ctrl+Z as "suspend" before any binding. A character of the Unicode private use area: no
/// keyboard types it. The plugin names the same character (`REDO_KEY` in hooks/register.ts; a test compares them).
pub const REDO_KEY: char = '\u{E01A}';

const INPUT_REDO: [(&str, &str); 3] = [
    (".claude-plugin/plugin.json", include_str!("../../data/mods/input-redo/.claude-plugin/plugin.json")),
    ("hooks/hooks.json", include_str!("../../data/mods/input-redo/hooks/hooks.json")),
    ("hooks/register.ts", include_str!("../../data/mods/input-redo/hooks/register.ts")),
];

/// The folder of the input-redo plugin, its files as this build has them (written when they differ or are missing).
pub fn input_redo(data: &std::path::Path) -> io::Result<PathBuf> {
    let dir = data.join("mods").join("input-redo");
    for (name, text) in INPUT_REDO {
        let path = dir.join(name);
        if fs::read_to_string(&path).is_ok_and(|have| have == text) { continue; }
        super::atomic_write(&path, text.as_bytes())?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::{INPUT_REDO, REDO_KEY};

    #[test]
    fn the_plugin_and_the_hub_name_one_redo_key() {
        let module = INPUT_REDO.iter().find(|(name, _)| name.ends_with("register.ts")).expect("the hooks module").1;
        let line = format!("const REDO_KEY = '\\u{:04X}'", REDO_KEY as u32);
        assert!(module.contains(&line), "hooks/register.ts must have the line: {line}");
    }

    #[test]
    fn the_hooks_file_names_the_module_that_is_shipped() {
        let hooks = INPUT_REDO.iter().find(|(name, _)| *name == "hooks/hooks.json").expect("hooks.json").1;
        assert!(hooks.contains("\"./register.ts\""));
    }
}
