//! The one folder type of the tests of the whole workspace: a folder of the test under the temporary folder, removed
//! with everything in it whatever way the test ends (its `Drop` runs on a failed assertion too), folders a test locked
//! included.

use std::path::{Path, PathBuf};

/// A test's own folder `rustam-TAG-PID-NAME` under the temporary folder, removed with everything in it when the test
/// drops this. It reads as `path`: the folder itself, or a file in it after `file`.
pub struct TestDir { root: PathBuf, path: PathBuf }
impl TestDir {
    /// Clears a leftover of the same name and creates the folder.
    pub fn new(tag: &str, name: &str) -> Self { Self::new_in(&std::env::temp_dir(), tag, name) }
    /// `new`, under `base` instead of the temporary folder (for a test that needs a folder the store does not take for a
    /// temporary one). The process number is in the name, and a process number comes again — in a fresh pid namespace
    /// (a container) every run starts from the same few numbers — so a leftover of the same name is cleared first.
    pub fn new_in(base: &Path, tag: &str, name: &str) -> Self {
        let root = base.join(format!("rustam-{tag}-{}-{name}", std::process::id()));
        remove(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { path: root.clone(), root }
    }
    /// The same folder, read as the file `leaf` in it.
    pub fn file(mut self, leaf: &str) -> Self {
        self.path = self.root.join(leaf);
        self
    }
    /// The folder itself (also after `file`).
    pub fn root(&self) -> &Path { &self.root }
    /// What this reads as: the folder, or the file in it after `file`.
    pub fn path(&self) -> &Path { &self.path }
}
impl std::ops::Deref for TestDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf { &self.path }
}
impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path { &self.path }
}
impl Drop for TestDir {
    fn drop(&mut self) { remove(&self.root); }
}

/// Removes `root` with everything in it. A folder a test took the rights from cannot be listed or emptied, so each
/// folder (never a link: what it points to is not the test's) gets its owner's rights back before it is gone through.
fn remove(root: &Path) {
    give_back(root);
    let _ = std::fs::remove_dir_all(root);
}
fn give_back(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
    if !meta.is_dir() { return; }
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(meta.permissions().mode() | 0o700));
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() { give_back(&entry.path()); }
}

#[cfg(test)]
mod tests {
    use super::TestDir;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_folder_with_locked_folders_in_it_is_removed_even_when_the_test_fails() {
        let dir = TestDir::new("testdir", "locked");
        let root = dir.to_path_buf();
        let locked = root.join("claude/projects/s2");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("tool.txt"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(root.join("claude"), std::fs::Permissions::from_mode(0o500)).unwrap();
        let outcome = std::panic::catch_unwind(move || { let _held = dir; panic!("an assertion of the test fails") });
        assert!(outcome.is_err());
        assert!(!root.exists(), "the folder and its locked folders went with the unwinding");
    }
    #[test]
    fn a_folder_of_a_process_number_that_came_before_starts_empty_and_goes_with_its_test() {
        let base = TestDir::new("testdir", "base");
        // What an earlier run in a fresh pid namespace left under the same process number.
        let stale = base.join(format!("rustam-m5-{}-again", std::process::id()));
        std::fs::create_dir_all(stale.join("home/data/rustam/trash/old-entry")).unwrap();
        let dir = TestDir::new_in(&base, "m5", "again");
        assert_eq!(*dir, stale);
        assert_eq!(std::fs::read_dir(&stale).unwrap().count(), 0, "nothing of the earlier run is left in it");
        drop(dir);
        assert!(!stale.exists(), "it goes with the test");
    }
    #[test]
    fn a_file_reading_still_removes_the_whole_folder() {
        let file = TestDir::new("testdir", "failed").file("x.json");
        let root = file.root().to_path_buf();
        assert_eq!(file.path(), root.join("x.json"));
        std::fs::write(&*file, "{}").unwrap();
        let outcome = std::panic::catch_unwind(move || { let _held = file; panic!("an assertion of the test fails") });
        assert!(outcome.is_err());
        assert!(!root.exists(), "the folder went with the unwinding");
    }
}
