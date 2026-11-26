//! Words that bias recognition: a fixed list, the project folder name and the words of the git branch
//! (`P`, `Q` and `Z` of `useVoice`), and their cleaning for the `x-config-keyterms` header (`H` of `voice_stream`).

use std::path::Path;

/// The fixed list (`Z`).
const BASE: &[&str] = &[
    "MCP",
    "symlink",
    "grep",
    "regex",
    "localhost",
    "codebase",
    "TypeScript",
    "JSON",
    "OAuth",
    "webhook",
    "gRPC",
    "dotfiles",
    "subagent",
    "worktree",
];

/// At most this many words are sent (`ee`).
const MAX_TERMS: usize = 50;

/// The header value is at most this long (`B`).
const MAX_HEADER: usize = 1024;

/// Length as JavaScript counts it (UTF-16 units).
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Splits an identifier into words: camelCase humps and `-_./` and whitespace separate (`Q`).
pub(crate) fn split_words(s: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(s.len() + 8);
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if prev.is_some_and(|p| p.is_ascii_lowercase()) && c.is_ascii_uppercase() {
            spaced.push(' ');
        }
        spaced.push(c);
        prev = Some(c);
    }
    spaced
        .split(|c: char| matches!(c, '-' | '_' | '.' | '/') || c.is_whitespace())
        .map(str::trim)
        .filter(|w| js_len(w) > 2 && js_len(w) <= 20)
        .map(str::to_string)
        .collect()
}

/// The folder that holds the project's `HEAD`: `.git` itself, or, in a worktree or a submodule, where its `.git` file
/// points (`gitdir: <path>`, relative to the project when not absolute).
fn git_dir(project: &Path) -> Option<std::path::PathBuf> {
    let dot = project.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let link = std::fs::read_to_string(&dot).ok()?;
    let path = link.lines().next()?.strip_prefix("gitdir:")?.trim();
    (!path.is_empty()).then(|| project.join(path))
}

/// The current branch of the project from its `HEAD` (`ref: refs/heads/<branch>`); `None` when detached or absent.
fn branch(project: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir(project)?.join("HEAD")).ok()?;
    let name = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The words for one dictation (`P`): the fixed list, the project folder name, the branch words; unique, at most 50.
pub(crate) fn collect(project: Option<&Path>) -> Vec<String> {
    let mut terms: Vec<String> = BASE.iter().map(|s| s.to_string()).collect();
    let add = |w: String, terms: &mut Vec<String>| {
        if !terms.contains(&w) {
            terms.push(w);
        }
    };
    if let Some(project) = project {
        if let Some(name) = project.file_name().and_then(|n| n.to_str())
            && js_len(name) > 2
            && js_len(name) <= 50
        {
            add(name.to_string(), &mut terms);
        }
        if let Some(branch) = branch(project) {
            for w in split_words(&branch) {
                add(w, &mut terms);
            }
        }
    }
    terms.truncate(MAX_TERMS);
    terms
}

/// The header value (`H`): commas become spaces, non-printable-ASCII is dropped, whitespace is collapsed;
/// unique, comma-joined, at most 1024 characters (the word that would overflow and all after it are dropped).
pub(crate) fn header(terms: &[String]) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut size = 0;
    for t in terms {
        let printable: String = t.replace(',', " ").chars().filter(|c| matches!(c, '\x20'..='\x7e')).collect();
        let clean = printable.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.is_empty() || seen.contains(&clean) {
            continue;
        }
        let cost = clean.len() + usize::from(!seen.is_empty());
        if size + cost > MAX_HEADER {
            break;
        }
        size += cost;
        seen.push(clean);
    }
    seen.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn split_table() {
        let cases: &[(&str, &[&str])] = &[
            ("main", &["main"]),
            ("feature/voiceInput", &["feature", "voice", "Input"]),
            ("fix-ws_reconnect.v2", &["fix", "reconnect"]),
            ("a/bb/ccc", &["ccc"]),
            ("HTTPServer", &["HTTPServer"]),
            ("x/abcdefghijklmnopqrstuvwxyz", &[]),
            ("  spaced  out ", &["spaced", "out"]),
        ];
        for (input, words) in cases {
            assert_eq!(split_words(input), strings(words), "{input}");
        }
    }

    #[test]
    fn header_table() {
        let long = "x".repeat(1020);
        let cases: Vec<(Vec<String>, String)> = vec![
            (strings(&[]), String::new()),
            (strings(&["MCP", "grep"]), "MCP,grep".into()),
            (strings(&["a,b", "  two   words "]), "a b,two words".into()),
            (strings(&["русский", "ok"]), "ok".into()),
            (strings(&["Café", "\tTab\nNew"]), "Caf,TabNew".into()),
            (strings(&["dup", "dup", "d,up"]), "dup,d up".into()),
            (vec![long.clone(), "abc".into(), "de".into()], format!("{long},abc")),
            (vec![long.clone(), "abcd".into(), "e".into()], long),
        ];
        for (input, want) in cases {
            assert_eq!(header(&input), want, "{input:?}");
        }
    }

    #[test]
    fn collect_from_project() {
        let dir = std::env::temp_dir().join(format!("rustam-voice-kt-{}", std::process::id()));
        let project = dir.join("myProject");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/feature/voiceInput\n").unwrap();
        let terms = collect(Some(&project));
        let mut want = strings(BASE);
        want.extend(strings(&["myProject", "feature", "voice", "Input"]));
        assert_eq!(terms, want);
        std::fs::write(project.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(collect(Some(&project)).len(), BASE.len() + 1);
        assert_eq!(collect(Some(Path::new("/x/ab"))), strings(BASE));
        assert_eq!(collect(None), strings(BASE));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_worktree_or_submodule_gives_the_branch_of_the_folder_its_git_file_names() {
        let dir = std::env::temp_dir().join(format!("rustam-voice-wt-{}", std::process::id()));
        let tree = dir.join("tree");
        let held = dir.join("repo/.git/worktrees/tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&held).unwrap();
        std::fs::write(held.join("HEAD"), "ref: refs/heads/fixVoice\n").unwrap();
        std::fs::write(tree.join(".git"), "gitdir: ../repo/.git/worktrees/tree\n").unwrap();
        assert_eq!(branch(&tree).as_deref(), Some("fixVoice"));
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", held.display())).unwrap();
        assert_eq!(branch(&tree).as_deref(), Some("fixVoice"), "an absolute path");
        std::fs::write(tree.join(".git"), "not a link\n").unwrap();
        assert_eq!(branch(&tree), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
