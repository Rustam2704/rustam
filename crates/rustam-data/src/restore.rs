//! Restoring Claude transcripts kept by the hub trash.
use std::{fs, io, path::{Component, Path, PathBuf}};
use crate::store::sessions_fs::{self, TrashManifest};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashEntry {
    pub folder: PathBuf,
    pub id: String,
    pub name: String,
    pub project: PathBuf,
    pub time: chrono::DateTime<chrono::Utc>,
    pub paths: Vec<PathBuf>,
    pub moved_to: Option<PathBuf>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrashList { pub entries: Vec<TrashEntry>, pub unreadable: usize }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored { pub name: String, pub paths: Vec<PathBuf> }
pub type RestoreError = io::Error;

pub fn list_in(root: &Path) -> TrashList {
    let mut list = TrashList::default();
    let Ok(folders) = fs::read_dir(root) else { return list };
    for folder in folders {
        let Ok(folder) = folder else { list.unreadable += 1; continue };
        // a deletion that is being written now (`sessions_fs::trash_copy` names its entry only when it is complete) is
        // no entry yet and no broken copy either
        if folder.file_name().to_string_lossy().starts_with('.') { continue; }
        if !folder.file_type().is_ok_and(|kind| kind.is_dir()) { list.unreadable += 1; continue; }
        let path = folder.path();
        let Ok(bytes) = fs::read(path.join("manifest.json")) else { list.unreadable += 1; continue };
        let Ok(manifest) = serde_json::from_slice::<TrashManifest>(&bytes) else { list.unreadable += 1; continue };
        let mut paths = vec![manifest.path.clone()];
        if path.join(&manifest.id).is_dir() { paths.push(manifest.path.parent().unwrap_or(Path::new("")).join(&manifest.id)); }
        let name = kept_name(&path.join(format!("{}.jsonl", manifest.id))).unwrap_or_else(|| manifest.id.clone());
        list.entries.push(TrashEntry { folder: path, id: manifest.id, name, project: manifest.cwd, time: manifest.time, paths, moved_to: manifest.moved_to });
    }
    list.entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
    list
}

/// How long a name of the list may be (characters): a row is one line of the dialog, with the project and the age after it.
const NAME_CHARS: usize = 48;
/// What the owner knows the kept conversation by: its title as the lists show it (the index's reading of the transcript),
/// else its first prompt; one line, cut to `NAME_CHARS`. `None` (the caller shows the id): the copy does not parse or
/// says nothing.
fn kept_name(transcript: &Path) -> Option<String> {
    let session = crate::store::index::parse_session(transcript).ok()?;
    let words = [session.title, session.first_prompt].into_iter().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).find(|t| !t.is_empty())?;
    Some(if words.chars().count() > NAME_CHARS { words.chars().take(NAME_CHARS - 1).chain(['…']).collect() } else { words })
}

fn refuse(text: impl Into<String>) -> io::Error { io::Error::other(text.into()) }
fn inside(root: &Path, path: &Path) -> bool {
    path.is_absolute() && path.strip_prefix(root).is_ok_and(|rest| rest.components().all(|c| matches!(c, Component::Normal(_))) && rest.components().count() == 2)
}
fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    if source.is_dir() {
        fs::create_dir(target)?;
        for child in fs::read_dir(source)? {
            let child = child?;
            if child.file_type()?.is_symlink() { return Err(refuse("A kept file is a symlink")); }
            copy_tree(&child.path(), &target.join(child.file_name()))?;
        }
    } else { fs::copy(source, target)?; }
    fs::File::open(target)?.sync_all()
}
fn remove(path: &Path) -> io::Result<()> { if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) } }

/// The trash keeps its source until every destination has been installed. A failed install removes every installed
/// destination and every staging copy. The caller supplies the Claude projects root; manifest paths never choose it.
pub fn restore_in(entry: &TrashEntry, projects_root: &Path) -> Result<Restored, RestoreError> {
    let root = fs::canonicalize(projects_root).map_err(|_| refuse(format!("The Claude projects folder does not exist: {}", projects_root.display())))?;
    let bytes = fs::read(entry.folder.join("manifest.json"))?;
    let manifest: TrashManifest = serde_json::from_slice(&bytes).map_err(|_| refuse("The trash manifest is unreadable"))?;
    if manifest.id.is_empty() || !manifest.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { return Err(refuse("The trash manifest has an invalid conversation ID")); }
    let source = entry.folder.join(format!("{}.jsonl", manifest.id));
    let sibling = entry.folder.join(&manifest.id);
    let mut files = vec![(source, manifest.path.clone())];
    if sibling.exists() { files.push((sibling, manifest.path.parent().unwrap_or(Path::new("")).join(&manifest.id))); }
    if let Some(target) = &manifest.moved_to {
        let moved = root.join(sessions_fs::encode(target)).join(format!("{}.jsonl", manifest.id));
        if moved.exists() { return Err(refuse(format!("This conversation was moved to {} and still exists there; restoring would duplicate it", target.display()))); }
    }
    let mut made_project = None;
    for (source, target) in &files {
        if !inside(&root, target) || target.file_name() != source.file_name() { return Err(refuse(format!("The manifest path is outside the Claude projects folder: {}", target.display()))); }
        if fs::symlink_metadata(target).is_ok() { return Err(refuse(format!("The original place is occupied: {}", target.display()))); }
        let project = target.parent().unwrap();
        if project.exists() {
            if fs::canonicalize(project)? != root.join(project.file_name().unwrap()) { return Err(refuse(format!("The project folder is a link: {}", project.display()))); }
        } else if !root.is_dir() { return Err(refuse(format!("The original folder no longer exists: {}", project.display()))); }
        if !source.exists() { return Err(refuse(format!("The kept file is missing: {}", source.display()))); }
    }
    let project = files[0].1.parent().unwrap();
    if !project.exists() { fs::create_dir(project)?; made_project = Some(project.to_path_buf()); }
    let mut staged = Vec::new();
    let mut installed = Vec::new();
    let result = (|| -> io::Result<()> {
        for (source, target) in &files {
            let stage = target.with_file_name(format!(".rustam-restore-{}-{}", std::process::id(), target.file_name().unwrap().to_string_lossy()));
            if stage.exists() { return Err(refuse(format!("A restore staging place is occupied: {}", stage.display()))); }
            copy_tree(source, &stage)?;
            staged.push(stage);
        }
        fs::File::open(project)?.sync_all()?;
        for ((_, target), stage) in files.iter().zip(&staged) {
            if fs::symlink_metadata(target).is_ok() { return Err(refuse(format!("The original place is occupied: {}", target.display()))); }
            fs::rename(stage, target)?;
            installed.push(target.clone());
        }
        fs::File::open(project)?.sync_all()
    })();
    if let Err(error) = result {
        for target in installed.into_iter().rev() { let _ = remove(&target); }
        for stage in staged { if stage.exists() { let _ = remove(&stage); } }
        if let Some(project) = made_project { let _ = fs::remove_dir(project); }
        return Err(error);
    }
    fs::remove_dir_all(&entry.folder)?;
    Ok(Restored { name: entry.name.clone(), paths: files.into_iter().map(|(_, target)| target).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup(name: &str) -> (crate::test_dir::TestDir, PathBuf, PathBuf, PathBuf) {
        let temp = crate::test_dir::TestDir::new("restore", name);
        let root = temp.join("claude/projects");
        let project = root.join("project");
        let trash = temp.join("trash");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&trash).unwrap();
        (temp, root, project, trash)
    }
    fn kept(trash: &Path, original: &Path, moved_to: Option<PathBuf>) -> PathBuf {
        let folder = trash.join("copy");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("session.jsonl"), b"exact transcript\n").unwrap();
        let manifest = TrashManifest { id: "session".into(), cwd: PathBuf::from("/original/project"), path: original.to_path_buf(), moved_to, time: chrono::Utc::now() };
        fs::write(folder.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
        folder
    }
    #[test]
    fn a_kept_conversation_is_listed_by_its_words_and_one_that_says_nothing_by_its_id() {
        let (_temp, _root, project, trash) = setup("names");
        let folder = kept(&trash, &project.join("session.jsonl"), None);
        assert_eq!(list_in(&trash).entries[0].name, "session", "a copy that says nothing: the id");
        fs::write(folder.join("session.jsonl"), "{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{\"content\":\"Fix   the\\nbuild\"}}\n").unwrap();
        assert_eq!(list_in(&trash).entries[0].name, "Fix the build");
        let long = "word ".repeat(40);
        fs::write(folder.join("session.jsonl"), format!("{{\"cwd\":\"/tmp\",\"type\":\"user\",\"timestamp\":\"2026-10-30T00:00:00Z\",\"message\":{{\"content\":\"{long}\"}}}}\n")).unwrap();
        let name = list_in(&trash).entries[0].name.clone();
        assert!(name.chars().count() == NAME_CHARS && name.ends_with('…'), "{name:?}");
    }
    #[test]
    fn deleted_copy_lists_and_restores_transcript_and_sibling_byte_for_byte() {
        let (_temp, root, project, trash) = setup("whole");
        let folder = kept(&trash, &project.join("session.jsonl"), None);
        fs::create_dir(folder.join("session")).unwrap();
        fs::write(folder.join("session/data"), b"sibling bytes").unwrap();
        let list = list_in(&trash);
        assert_eq!((list.entries.len(), list.unreadable), (1, 0));
        assert_eq!(list.entries[0].paths.len(), 2);
        restore_in(&list.entries[0], &root).unwrap();
        assert_eq!(fs::read(project.join("session.jsonl")).unwrap(), b"exact transcript\n");
        assert_eq!(fs::read(project.join("session/data")).unwrap(), b"sibling bytes");
        assert!(!folder.exists());
    }
    #[test]
    fn occupied_original_refuses_without_touching_either_side() {
        let (_temp, root, project, trash) = setup("occupied");
        let folder = kept(&trash, &project.join("session.jsonl"), None);
        fs::write(project.join("session.jsonl"), b"new").unwrap();
        let entry = list_in(&trash).entries.remove(0);
        assert!(restore_in(&entry, &root).unwrap_err().to_string().contains("occupied"));
        assert_eq!(fs::read(project.join("session.jsonl")).unwrap(), b"new");
        assert_eq!(fs::read(folder.join("session.jsonl")).unwrap(), b"exact transcript\n");
    }
    #[test]
    fn manifest_outside_root_refuses() {
        let (temp, root, _project, trash) = setup("outside");
        let folder = kept(&trash, &temp.join("outside/session.jsonl"), None);
        let entry = list_in(&trash).entries.remove(0);
        assert!(restore_in(&entry, &root).unwrap_err().to_string().contains("outside"));
        assert!(folder.exists() && !temp.join("outside/session.jsonl").exists());
    }
    #[test]
    fn moved_copy_refuses_while_destination_exists() {
        let (_temp, root, project, trash) = setup("moved");
        let destination = PathBuf::from("/moved/project");
        let moved = root.join(sessions_fs::encode(&destination));
        fs::create_dir(&moved).unwrap();
        fs::write(moved.join("session.jsonl"), b"moved").unwrap();
        let folder = kept(&trash, &project.join("session.jsonl"), Some(destination));
        let entry = list_in(&trash).entries.remove(0);
        assert!(restore_in(&entry, &root).unwrap_err().to_string().contains("duplicate"));
        assert!(folder.exists() && !project.join("session.jsonl").exists());
    }
    #[test]
    fn broken_manifest_is_counted_and_skipped() {
        let (_temp, _root, _project, trash) = setup("broken");
        fs::create_dir(trash.join("broken")).unwrap();
        fs::write(trash.join("broken/manifest.json"), b"{").unwrap();
        let list = list_in(&trash);
        assert!(list.entries.is_empty() && list.unreadable == 1);
    }
}
