//! Opening what a text of the terminal names: a path (with a line number), a folder or a web address. A translation of
//! the open-path tool (its `resolve.rs`, `act.rs` and the `--resolve` loop of its command line) made part of rustam,
//! so a Ctrl+click works in any session of any user and starts no helper process to find out what to open.
//!
//! * [`resolve`]: from a text to a [`Target`] (the only effects are looking at the disk);
//! * [`act`]: what is done with a target — opened, shown in the file manager — through the [`act::Outside`] seam;
//! * [`kwin`]: the one-shot KWin script that raises the window of the program a file went to.
//!
//! Everything here may wait for the disk, a program or the bus: the window calls it on a worker thread.

pub mod act;
pub mod kwin;
pub mod resolve;

pub use resolve::Target;

use std::path::{Path, PathBuf};

/// `os.path.expanduser("~")`'s source: `$HOME` as it is, else the password database, else `~` itself (expanduser then
/// gives the text back unchanged). (open-path `main.rs` `home`)
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).or_else(|| resolve::uid_home().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("~"))
}

/// The first of `texts` that resolves (open-path's `--resolve [--cwd D] [--near W] -- TEXT...`): the readings of a word
/// glued to its neighbours, the longest first. An empty `cwd` stands for the process's own.
pub fn resolve_first(texts: &[String], cwd: &Path, home: &Path, near: Option<&str>) -> Option<Target> {
    resolve_first_in(texts, &resolve::Place::new(cwd, home), near)
}

/// [`resolve_first`] with the search of the request `place`: all the texts are looked for in its one list of folders.
pub fn resolve_first_in(texts: &[String], place: &resolve::Place, near: Option<&str>) -> Option<Target> {
    texts.iter().find_map(|text| resolve::resolve_in(text, place, near))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::tests::Temp;

    /// The port of open-path's `resolve_prints_path_tab_line` (`main.rs`): the first text that resolves wins.
    #[test]
    fn the_first_text_that_resolves_wins() {
        let d = Temp::new("first");
        let f = d.file("src/a.rs");
        let own = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
        let t = |line| Some(Target { path: f.clone(), line });
        assert_eq!(resolve_first(&own(&["plain words", "see src/a.rs:12."]), &d.0, &d.0, None), t(Some(12)));
        assert_eq!(resolve_first(&own(&["src/a.rs"]), &d.0, &d.0, None), t(None));
        assert_eq!(resolve_first(&own(&["src/a.rs"]), &d.0, &d.0, Some("b.rs")), None);
        assert_eq!(resolve_first(&own(&["nothing"]), &d.0, &d.0, None), None);
        assert_eq!(resolve_first(&own(&["https://x.org"]), &d.0, &d.0, None), Some(Target { path: "https://x.org".into(), line: None }));
    }
}
