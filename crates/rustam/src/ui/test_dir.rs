//! The one folder type of the window's tests: a folder of the test under the temporary folder, removed with everything
//! in it whatever way the test ends (its `Drop` runs on a failed assertion too), folders a test locked included.

use std::path::{Path, PathBuf};

/// A test's own folder `rustam-TAG-PID-NAME` under the temporary folder, removed with everything in it when the test
/// drops this. It reads as `path`: the folder itself, or a file in it after `file`.
pub(in crate::ui) struct TestDir { root: PathBuf, path: PathBuf }
impl TestDir {
    pub(in crate::ui) fn new(tag: &str, name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rustam-{tag}-{}-{name}", std::process::id()));
        remove(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { path: root.clone(), root }
    }
    /// The same folder, read as the file `leaf` in it.
    pub(in crate::ui) fn file(mut self, leaf: &str) -> Self {
        self.path = self.root.join(leaf);
        self
    }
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
    fn a_folder_with_locked_folders_in_it_is_removed_when_dropped() {
        let dir = TestDir::new("test-dir", "locked");
        let root = dir.to_path_buf();
        let locked = root.join("a/s2");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("tool.txt"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(root.join("a"), std::fs::Permissions::from_mode(0o500)).unwrap();
        drop(dir);
        assert!(!root.exists(), "the folder and its locked folders are gone");
    }
    #[test]
    fn a_failed_test_still_removes_its_folder() {
        let file = TestDir::new("test-dir", "failed").file("x.json");
        let root = file.parent().unwrap().to_path_buf();
        std::fs::write(&*file, "{}").unwrap();
        let outcome = std::panic::catch_unwind(move || { let _held = file; panic!("an assertion of the test fails") });
        assert!(outcome.is_err());
        assert!(!root.exists(), "the folder went with the unwinding");
    }
}
