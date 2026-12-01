//! From a text under the pointer to a path with an optional line number.
//!
//! A translation of open-path's `resolve.rs`, itself a translation of `resolve` and its helpers in the Python
//! `open-path` (28-120). The regular expressions of the original are hand-written scanners here; each scanner names its
//! pattern. The only effects are `stat` (existence) and reading the folders of the search roots ([`Place`]); the
//! original read `~/ai` and `~/ai/*`, one user's own layout, which rustam replaces with the session's project and the
//! project roots of its settings.

use std::cell::OnceCell;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

/// The most folders a relative name is looked for in beyond the session's folder and the home ([`Place::dirs`]).
pub const MAX_DIRS: usize = 400;

/// Where a relative name is looked for, for one request (one click, one menu, one hover): the session's folder, the
/// home, then each search root (the session's project, the project roots of the settings) and its sub-folders. The
/// roots' folders are listed once, at the first name that needs them, and every reading of the request is checked
/// against that one list: the readings of a word (glued, with blanks) do not walk the disk again each.
#[derive(Debug)]
pub struct Place {
    cwd: PathBuf,
    home: PathBuf,
    roots: Vec<PathBuf>,
    dirs: OnceCell<Vec<String>>,
}

impl Place {
    /// `cwd` empty: the process's own folder.
    pub fn new(cwd: &Path, home: &Path) -> Self {
        Self { cwd: cwd.to_path_buf(), home: home.to_path_buf(), roots: Vec::new(), dirs: OnceCell::new() }
    }

    /// The same with the search roots, the first first.
    pub fn with_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.roots = roots;
        self
    }

    /// The folders beyond the session's and the home, in the order they are tried: each root, then its sorted
    /// sub-folders; a root named twice counts once; at most [`MAX_DIRS`]. Listed at the first call only.
    pub fn dirs(&self) -> &[String] {
        self.dirs.get_or_init(|| {
            let mut out: Vec<String> = Vec::new();
            let add = |out: &mut Vec<String>, dir: String| {
                if out.len() < MAX_DIRS && !out.contains(&dir) {
                    out.push(dir);
                }
            };
            for root in &self.roots {
                let root = root.to_string_lossy().into_owned();
                if root.is_empty() || !Path::new(&root).is_dir() {
                    continue;
                }
                add(&mut out, root.clone());
                for dir in sorted_dirs(&root).unwrap_or_default() {
                    add(&mut out, dir);
                }
            }
            out
        })
    }
}

/// What a text resolves to. `path` is a `String` because a URL (`http(s):`, `mailto:`) is a target too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: String,
    pub line: Option<u32>,
}

/// The characters `str.strip("'\"“”`,;()[]<>")` removes (55, 111).
const QUOTES: &[char] = &['\'', '"', '“', '”', '`', ',', ';', '(', ')', '[', ']', '<', '>'];
/// `TRAILING = ".:,;!?"` (48): sentence punctuation glued to a path.
const TRAILING: &[char] = &['.', ':', ',', ';', '!', '?'];
/// The second `rstrip("'\"“”`)")` of `resolve_one` (56).
const CLOSING: &[char] = &['\'', '"', '“', '”', '`', ')'];

/// Python's `str.isspace()`, which is also what `\s` matches in a `str` pattern: Rust's `White_Space` plus the four
/// separators U+001C..U+001F.
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `[^\s<>\]\[()]`: a character of a path or a token.
fn token_char(c: char) -> bool {
    !(py_isspace(c) || matches!(c, '<' | '>' | ']' | '[' | '(' | ')'))
}

/// The byte length of the longest run of [`token_char`] at the start of `s`.
fn token_run(s: &str) -> usize {
    s.char_indices().find(|&(_, c)| !token_char(c)).map_or(s.len(), |(i, _)| i)
}

/// `re.finditer(r"\[[^]]*\]\(([^)]+)\)", form)`, group 1 of each match.
fn markdown_targets(form: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < form.len() {
        let rest = &form[at..];
        let Some(open) = rest.find('[') else { break };
        let start = at + open;
        // `[^]]*\]` can only end at the first `]`; then `\(` and `[^)]+\)` end at the first `)`, at least one character in.
        let after_bracket = &form[start + 1..];
        let matched = after_bracket.find(']').and_then(|close| {
            let tail = &after_bracket[close + 1..];
            let inner = tail.strip_prefix('(')?;
            let end = inner.find(')')?;
            (end > 0).then(|| (inner[..end].to_string(), start + 1 + close + 1 + 1 + end + 1))
        });
        match matched {
            Some((target, end)) => {
                out.push(target);
                at = end;
            }
            None => at = start + 1,
        }
    }
    out
}

/// `re.finditer(r"(?:<p1>|<p2>|...)[^\s<>\]\[()]+", form)` for literal prefixes tried in order, group 0 of each match.
fn prefixed_runs(form: &str, prefixes: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < form.len() {
        let rest = &form[at..];
        let found = prefixes.iter().find_map(|p| {
            let tail = rest.strip_prefix(p)?;
            let run = token_run(tail);
            (run > 0).then_some(p.len() + run)
        });
        match found {
            Some(len) => {
                out.push(rest[..len].to_string());
                at += len;
            }
            None => at += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    out
}

/// `re.findall(r"[^\s<>\]\[()]+", form)`.
fn tokens(form: &str) -> Vec<String> {
    form.split(|c: char| !token_char(c)).filter(|t| !t.is_empty()).map(str::to_string).collect()
}

/// `candidate_texts` (82-102): likely paths, longest/most explicit first, from the text without `\r`/`\n` and the text with its
/// whitespace collapsed (the second only when it differs).
pub fn candidate_texts(text: &str) -> Vec<String> {
    let joined: String = text.chars().filter(|&c| c != '\r' && c != '\n').collect();
    let collapsed = text.split(py_isspace).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let mut forms = vec![joined];
    if !forms.contains(&collapsed) {
        forms.push(collapsed);
    }
    let mut out = Vec::new();
    for form in &forms {
        out.extend(markdown_targets(form));
        out.extend(prefixed_runs(form, &["https:", "http:", "mailto:"]));
        out.extend(prefixed_runs(form, &["file://", "/", "~/", "../", "./"]));
        out.extend(tokens(form));
        out.push(form.clone());
    }
    out
}

/// `resolve` (105-120): the first candidate that resolves. With `near` (the word under the click) only a candidate containing it
/// counts; an empty `near` filters nothing (`if near and ...`).
pub fn resolve(text: &str, cwd: &Path, home: &Path, near: Option<&str>) -> Option<Target> {
    resolve_in(text, &Place::new(cwd, home), near)
}

/// [`resolve`] with the search of the request `place`.
pub fn resolve_in(text: &str, place: &Place, near: Option<&str>) -> Option<Target> {
    let mut seen: Vec<String> = Vec::new();
    for candidate in candidate_texts(text) {
        let candidate = candidate.trim_matches(QUOTES);
        if candidate.is_empty() || seen.iter().any(|s| s == candidate) {
            continue;
        }
        seen.push(candidate.to_string());
        if let Some(near) = near.filter(|n| !n.is_empty())
            && !candidate.contains(near)
        {
            continue;
        }
        if let Some(target) = resolve_one_in(candidate, place) {
            return Some(target);
        }
    }
    None
}

/// `resolve_one` (51-61): the text as written, then without trailing `.:,;!?` and then `'"“”`)`.
pub fn resolve_one(text: &str, cwd: &Path, home: &Path) -> Option<Target> {
    resolve_one_in(text, &Place::new(cwd, home))
}

/// [`resolve_one`] with the search of the request `place`.
pub fn resolve_one_in(text: &str, place: &Place) -> Option<Target> {
    let text = text.trim_matches(py_isspace).trim_matches(QUOTES);
    let bare = text.trim_end_matches(TRAILING).trim_end_matches(CLOSING);
    [text, bare].into_iter().filter(|f| !f.is_empty()).find_map(|form| resolve_form(form, place))
}

/// `re.match(r"^(.*?):(\d+)(?::\d+)?$", text)`: the head and the line. `.` does not cross a newline; the lazy head ends at the
/// first `:` whose rest is `\d+(:\d+)?`, with `$` also matching before one final `\n`.
fn split_line(text: &str) -> Option<(&str, u32)> {
    fn digits(s: &str) -> usize {
        s.bytes().take_while(u8::is_ascii_digit).count()
    }
    for (i, _) in text.match_indices(':') {
        let head = &text[..i];
        if head.contains('\n') {
            return None;
        }
        let rest = &text[i + 1..];
        let n = digits(rest);
        if n == 0 {
            continue;
        }
        let mut tail = &rest[n..];
        if let Some(col) = tail.strip_prefix(':') {
            let m = digits(col);
            if m > 0 {
                tail = &col[m..];
            }
        }
        if tail.is_empty() || tail == "\n" {
            return rest[..n].parse().ok().map(|line| (head, line));
        }
    }
    None
}

/// `_resolve_form` (64-79).
fn resolve_form(text: &str, place: &Place) -> Option<Target> {
    if ["https:", "http:", "mailto:"].iter().any(|p| text.starts_with(p)) {
        return Some(Target { path: text.to_string(), line: None });
    }
    let unquoted;
    let mut text = text;
    if let Some(rest) = text.strip_prefix("file://") {
        unquoted = String::from_utf8_lossy(&percent_decode(rest)).into_owned();
        text = &unquoted;
    }
    let mut line = None;
    // the existence check is on the text as it is, relative to the process's cwd (not `cwd`, not `~`-expanded): the original's
    if let Some((head, n)) = split_line(text)
        && !Path::new(text).exists()
    {
        text = head;
        line = Some(n);
    }
    let path = expand_user(text, &place.home);
    if path.starts_with('/') {
        return Path::new(&path).exists().then_some(Target { path, line });
    }
    let found = first_existing(&path, place)?;
    Some(Target { path: found, line })
}

/// `urllib.parse.unquote`'s bytes (the `percent-encoding` crate's `percent_decode_str` of open-path): `%` with two hex
/// digits is that byte, anything else stays as written.
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let hex = |at: usize| b.get(at).and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(hi), Some(lo)) = (hex(i + 1), hex(i + 2))
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// `os.path.expanduser(text)` with `home` standing for `$HOME` (`~`) and the password database for `~user`.
pub fn expand_user(text: &str, home: &Path) -> String {
    let Some(after) = text.strip_prefix('~') else { return text.to_string() };
    let i = after.find('/').unwrap_or(after.len());
    let name = &after[..i];
    let userhome = if name.is_empty() {
        home.to_string_lossy().into_owned()
    } else {
        match user_home(name) {
            Some(h) => h,
            None => return text.to_string(),
        }
    };
    let joined = format!("{}{}", userhome.trim_end_matches('/'), &after[i..]);
    if joined.is_empty() { "/".to_string() } else { joined }
}

/// `pwd.getpwnam(name).pw_dir`.
fn user_home(name: &str) -> Option<String> {
    let cname = CString::new(name).ok()?;
    passwd_dir(|pwd, buf, len, result| {
        // SAFETY: every pointer is valid for the call; `buf` has `len` bytes.
        unsafe { libc::getpwnam_r(cname.as_ptr(), pwd, buf, len, result) }
    })
}

/// `pwd.getpwuid(os.getuid()).pw_dir`: the home when `$HOME` is not set.
pub fn uid_home() -> Option<String> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    passwd_dir(|pwd, buf, len, result| {
        // SAFETY: every pointer is valid for the call; `buf` has `len` bytes.
        unsafe { libc::getpwuid_r(uid, pwd, buf, len, result) }
    })
}

fn passwd_dir(call: impl Fn(*mut libc::passwd, *mut libc::c_char, usize, *mut *mut libc::passwd) -> libc::c_int) -> Option<String> {
    let mut buf: Vec<libc::c_char> = vec![0; 4096];
    loop {
        // SAFETY: `passwd` is plain old data; the call fills it.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = call(&mut pwd, buf.as_mut_ptr(), buf.len(), &mut result);
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: on success `pw_dir` points to a NUL-terminated string inside `buf`, alive here.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        return Some(dir.to_string_lossy().into_owned());
    }
}

/// `posixpath.join(a, b)` for a relative `b`.
fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') {
        b.to_string()
    } else if a.is_empty() || a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `posixpath.normpath`.
pub fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let initial = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else if path.starts_with('/') {
        1
    } else {
        0
    };
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".." || (initial == 0 && comps.is_empty()) || comps.last() == Some(&"..") {
            comps.push(comp);
        } else {
            comps.pop();
        }
    }
    let joined = format!("{}{}", "/".repeat(initial), comps.join("/"));
    if joined.is_empty() { ".".to_string() } else { joined }
}

/// `os.getcwd()` as a string.
fn process_cwd() -> String {
    std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `os.path.abspath(path)`.
pub fn abspath(path: &str) -> String {
    if path.starts_with('/') { normpath(path) } else { normpath(&join(&process_cwd(), path)) }
}

/// `sorted(entry.path for entry in os.scandir(dir) if entry.is_dir())`; an error anywhere gives `None` (the original's `except
/// OSError`, which also drops the entries read before the error).
fn sorted_dirs(dir: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let path = join(dir, &entry.file_name().to_string_lossy());
        if std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            out.push(path);
        }
    }
    out.sort();
    Some(out)
}

/// `candidates(text, cwd)` (28-45) up to the first guess that exists: `cwd` (the process's cwd when empty), the home, then
/// the folders of the search roots ([`Place::dirs`], listed only when the guesses before them failed, as the
/// original's generator read its `~/ai/*` and `~/ai/*/*`).
fn first_existing(text: &str, place: &Place) -> Option<String> {
    let exists = |p: &str| Path::new(p).exists();
    let cwd = place.cwd.to_string_lossy();
    let cwd = if cwd.is_empty() { process_cwd() } else { cwd.into_owned() };
    let first = abspath(&join(&cwd, text));
    if exists(&first) {
        return Some(first);
    }
    let home = expand_user("~", &place.home);
    let in_home = join(&home, text);
    if exists(&in_home) {
        return Some(in_home);
    }
    place.dirs().iter().map(|dir| join(dir, text)).find(|guess| exists(guess))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// A fresh directory of the test (`rustam_testdir::TestDir`), removed on drop (the second field is held for that).
    pub(crate) struct Temp(pub PathBuf, #[allow(dead_code, reason = "held for its drop")] rustam_testdir::TestDir);

    impl Temp {
        pub(crate) fn new(tag: &str) -> Temp {
            let dir = rustam_testdir::TestDir::new("openpath", tag);
            Temp(dir.path().to_path_buf(), dir)
        }
        pub(crate) fn file(&self, rel: &str) -> String {
            let p = self.0.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).ok();
            }
            fs::write(&p, b"x").ok();
            p.to_string_lossy().into_owned()
        }
        pub(crate) fn dir(&self, rel: &str) -> String {
            let p = self.0.join(rel);
            fs::create_dir_all(&p).ok();
            p.to_string_lossy().into_owned()
        }
        pub(crate) fn s(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    fn t(path: &str, line: Option<u32>) -> Option<Target> {
        Some(Target { path: path.to_string(), line })
    }

    // the port of tests/test_kitty_context_click.py::test_path_under_pointer (the kitten passes the row and the cwd of the child);
    // the tree of the original's project stands in a folder of the test here
    #[test]
    fn path_under_pointer() {
        let home = Temp::new("pup");
        let tree = Temp::new("pup-tree");
        let root = tree.0.clone();
        let want = tree.file("desktop/bin/open-path");
        assert_eq!(resolve("Open desktop/bin/open-path:42", &root, &home.0, None), t(&want, Some(42)));
        assert_eq!(resolve("Open desktop/bin/open-path:42", &root, &home.0, Some("bin")), t(&want, Some(42)));
    }

    // the port of test_plain_words_under_pointer
    #[test]
    fn plain_words_under_pointer() {
        let home = Temp::new("plain");
        let tree = Temp::new("plain-tree");
        let root = tree.0.clone();
        assert_eq!(resolve("ordinary words without paths", &root, &home.0, None), None);
        assert_eq!(resolve("ordinary words without paths", &root, &home.0, Some("words")), None);
    }

    #[test]
    fn every_candidate_form_in_order() {
        let text = "see [doc](a b.md) at https://x.org/p(1) or mailto:me@x, file:///t/%20q ~/n ../up ./here /abs end";
        let want = [
            // markdown link targets
            "a b.md",
            // URLs
            "https://x.org/p",
            "mailto:me@x,",
            // path starts
            "//x.org/p",
            "file:///t/%20q",
            "~/n",
            "../up",
            "./here",
            "/abs",
            // every token
            "see",
            "doc",
            "a",
            "b.md",
            "at",
            "https://x.org/p",
            "1",
            "or",
            "mailto:me@x,",
            "file:///t/%20q",
            "~/n",
            "../up",
            "./here",
            "/abs",
            "end",
            // the whole form (one form: no `\r`/`\n`, no runs of whitespace)
            text,
        ];
        assert_eq!(candidate_texts(text), want);
    }

    #[test]
    fn both_forms_when_a_wrap_is_a_newline() {
        let got = candidate_texts("/a/b\nc d");
        // form 1 joins the wrap without a separator, form 2 makes it one space
        assert_eq!(got, ["/a/bc", "/a/bc", "d", "/a/bc d", "/a/b", "/a/b", "c", "d", "/a/b c d"]);
    }

    #[test]
    fn markdown_scanner_edges() {
        assert_eq!(markdown_targets("[a](b) [c]() [d] (e) [[x]](y)"), ["b"]);
        assert_eq!(markdown_targets("[x](y z)[p](q)"), ["y z", "q"]);
        assert_eq!(markdown_targets("[[x](y)"), ["y"]);
    }

    #[test]
    fn prefix_scanner_edges() {
        let p = ["file://", "/", "~/", "../", "./"];
        assert_eq!(prefixed_runs("file:// x", &p), ["//"]);
        assert_eq!(prefixed_runs("../ ..x ./", &p), Vec::<String>::new());
        assert_eq!(prefixed_runs("a/b", &p), ["/b"]);
        assert_eq!(prefixed_runs("https: http://h", &["https:", "http:", "mailto:"]), ["http://h"]);
        assert_eq!(prefixed_runs("xhttps://h", &["https:", "http:", "mailto:"]), ["https://h"]);
    }

    #[test]
    fn urls_are_targets_as_they_are() {
        let home = Temp::new("url");
        assert_eq!(resolve("go to https://example.org/a.", &home.0, &home.0, None), t("https://example.org/a.", None));
        assert_eq!(resolve_one("mailto:me@x.org", &home.0, &home.0), t("mailto:me@x.org", None));
    }

    #[test]
    fn markdown_link_target_resolves() {
        let d = Temp::new("md");
        let f = d.file("docs/a.md");
        assert_eq!(resolve("see [the doc](docs/a.md) now", &d.0, &d.0, None), t(&f, None));
    }

    #[test]
    fn trailing_punctuation() {
        let d = Temp::new("punct");
        let f = d.file("x/y.md");
        assert_eq!(resolve(&format!("see `{f}`."), &d.0, &d.0, None), t(&f, None));
        assert_eq!(resolve(&format!("({f})!"), &d.0, &d.0, None), t(&f, None));
        assert_eq!(resolve_one(&format!("\"{f}\"?"), &d.0, &d.0), t(&f, None));
        assert_eq!(resolve_one(&format!("{f}.\"'"), &d.0, &d.0), t(&f, None));
    }

    #[test]
    fn file_uri_and_percent_twenty() {
        let d = Temp::new("uri");
        let f = d.file("with space.txt");
        let uri = format!("file://{}", f.replace(' ', "%20"));
        assert_eq!(resolve(&uri, &d.0, &d.0, None), t(&f, None));
        assert_eq!(resolve_one(&format!("{uri}:3"), &d.0, &d.0), t(&f, Some(3)));
    }

    #[test]
    fn percent_escapes_decode_as_the_crate_did() {
        assert_eq!(percent_decode("/a%20b/%D0%BF%d0%b8"), "/a b/пи".as_bytes());
        assert_eq!(percent_decode("100%"), b"100%");
        assert_eq!(percent_decode("%zz%4"), b"%zz%4");
        assert_eq!(String::from_utf8_lossy(&percent_decode("%FF")), "\u{FFFD}");
    }

    #[test]
    fn line_and_column() {
        let d = Temp::new("line");
        let f = d.file("src/m.rs");
        assert_eq!(resolve(&format!("{f}:42"), &d.0, &d.0, None), t(&f, Some(42)));
        assert_eq!(resolve(&format!("at {f}:42:7: error"), &d.0, &d.0, None), t(&f, Some(42)));
        assert_eq!(resolve("src/m.rs:42:7", &d.0, &d.0, None), t(&f, Some(42)));
        assert_eq!(split_line("a:b:12"), Some(("a:b", 12)));
        assert_eq!(split_line("a:12:x"), None);
        assert_eq!(split_line("a:1:2:3"), Some(("a:1", 2)));
        assert_eq!(split_line("a:007"), Some(("a", 7)));
        assert_eq!(split_line("a:5\n"), Some(("a", 5)));
    }

    #[test]
    fn a_path_that_really_contains_the_line_suffix() {
        let d = Temp::new("colon");
        let f = d.file("log:42");
        assert_eq!(resolve_one(&f, &d.0, &d.0), t(&f, None));
        // relative: the existence check runs against the process's cwd, so the suffix is split off and `log` is looked for
        assert_eq!(resolve_one("log:42", &d.0, &d.0), None);
        let g = d.file("log");
        assert_eq!(resolve_one("log:42", &d.0, &d.0), t(&g, Some(42)));
    }

    #[test]
    fn tilde_is_the_given_home() {
        let d = Temp::new("tilde");
        let f = d.file("notes/n.md");
        assert_eq!(resolve("~/notes/n.md", Path::new("/"), &d.0, None), t(&f, None));
        assert_eq!(expand_user("~", Path::new("/h/u/")), "/h/u");
        assert_eq!(expand_user("~/x", Path::new("/")), "/x");
        assert_eq!(expand_user("~", Path::new("")), "/");
        assert_eq!(expand_user("a~/x", Path::new("/h")), "a~/x");
        assert_eq!(expand_user("~no-such-user-open-path/x", Path::new("/h")), "~no-such-user-open-path/x");
    }

    #[test]
    fn the_search_order_cwd_home_then_the_roots_and_their_folders() {
        let home = Temp::new("order-home");
        let cwd = Temp::new("order-cwd");
        let rel = "f.txt";
        let (project, root) = (home.dir("work/proj"), home.dir("code"));
        let all = [
            cwd.file(rel),
            home.file(rel),
            home.file("work/proj/f.txt"),
            home.file("work/proj/sub/f.txt"),
            home.file("code/f.txt"),
            home.file("code/a/f.txt"),
            home.file("code/b/f.txt"),
        ];
        home.file("code/plainfile");
        // no longer a place of its own: a user's `~/ai` is searched only when the settings name it a root
        home.file("ai/x/g.txt");
        let place = Place::new(&cwd.0, &home.0).with_roots(vec![project.into(), root.clone().into(), root.into(), "/nonexistent".into()]);
        for (i, want) in all.iter().enumerate() {
            assert_eq!(resolve_one_in(rel, &place), t(want, None), "step {i}");
            fs::remove_file(want).ok();
        }
        assert_eq!(resolve_one_in(rel, &place), None);
        assert_eq!(resolve_one_in("g.txt", &place), None);
        assert_eq!(resolve_one("g.txt", &cwd.0, &home.0), None);
        // listed once, the root named twice counted once, the missing one left out
        assert_eq!(place.dirs().iter().map(|d| d.strip_prefix(&home.s()).unwrap_or(d)).collect::<Vec<_>>(), ["/work/proj", "/work/proj/sub", "/code", "/code/a", "/code/b"]);
        // a relative path from cwd is normalised, one in the home is not
        let up = cwd.dir("sub");
        let norm = format!("{}/f2", cwd.s());
        cwd.file("f2");
        assert_eq!(resolve_one("../f2", Path::new(&up), &home.0), t(&norm, None));
        home.file("x/f3");
        assert_eq!(resolve_one("x/../x/f3", Path::new("/nonexistent"), &home.0), t(&format!("{}/x/../x/f3", home.s()), None));
    }

    #[test]
    fn an_absolute_path_is_returned_as_written() {
        let d = Temp::new("abs");
        d.file("a/b");
        let written = format!("{}/a/../a/b", d.s());
        assert_eq!(resolve_one(&written, Path::new("/"), &d.0), t(&written, None));
        assert_eq!(resolve_one(&format!("{}/missing", d.s()), Path::new("/"), &d.0), None);
    }

    #[test]
    fn near_filters_the_candidates() {
        let d = Temp::new("near");
        let a = d.file("one.md");
        let b = d.file("two.md");
        let text = format!("{a} and {b}");
        assert_eq!(resolve(&text, &d.0, &d.0, None), t(&a, None));
        assert_eq!(resolve(&text, &d.0, &d.0, Some("two")), t(&b, None));
        assert_eq!(resolve(&text, &d.0, &d.0, Some("")), t(&a, None));
        assert_eq!(resolve(&text, &d.0, &d.0, Some("three")), None);
    }

    #[test]
    fn whitespace_is_pythons() {
        assert!(py_isspace('\u{1f}') && py_isspace('\u{a0}') && py_isspace('\u{3000}'));
        assert!(!py_isspace('\u{200b}') && !py_isspace('x'));
        assert_eq!(candidate_texts("a\u{1c}b"), ["a", "b", "a\u{1c}b", "a", "b", "a b"]);
    }

    #[test]
    fn normpath_is_posixpaths() {
        assert_eq!(normpath("/a/./b/../c"), "/a/c");
        assert_eq!(normpath("//a//b"), "//a/b");
        assert_eq!(normpath("///a"), "/a");
        assert_eq!(normpath("../a/.."), "..");
        assert_eq!(normpath("/.."), "/");
        assert_eq!(normpath(""), ".");
        assert_eq!(normpath("a/.."), ".");
    }
}
