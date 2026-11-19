//! The one folder type of this crate's tests (the library's and, by `#[path]`, those of `tests/`): a folder of the test
//! under the temporary folder, removed with everything in it whatever way the test ends (its `Drop` runs on a failed
//! assertion too), folders a test locked included.

use std::path::{Path, PathBuf};

/// A test's own folder `rustam-TAG-PID-NAME` under the temporary folder, removed with everything in it when the test
/// drops this. It reads as the folder's path.
pub struct TestDir(PathBuf);
impl TestDir {
    pub fn new(tag: &str, name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rustam-{tag}-{}-{name}", std::process::id()));
        remove(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl std::ops::Deref for TestDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf { &self.0 }
}
impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path { &self.0 }
}
impl Drop for TestDir {
    fn drop(&mut self) { remove(&self.0); }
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
        let dir = TestDir::new("data-test-dir", "locked");
        let root = dir.to_path_buf();
        let locked = root.join("claude/projects/s2");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("tool.txt"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let outcome = std::panic::catch_unwind(move || { let _held = dir; panic!("an assertion of the test fails") });
        assert!(outcome.is_err());
        assert!(!root.exists(), "the folder and its locked folder went with the unwinding");
    }
}
