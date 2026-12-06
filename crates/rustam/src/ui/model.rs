use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status { Idle, Working, Blocked, Done, Gone }

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectRow {
    pub id: u64,
    pub name: String,
    pub path: String,
    /// The project folder as it is on disk (`path` is the short form for the eye).
    pub dir: std::path::PathBuf,
    pub subtitle: String,
    /// The summary as the registry has it (`subtitle` is its clipped form for the list).
    pub summary: String,
    /// The key files of the project, as the registry has them.
    pub key_files: Vec<std::path::PathBuf>,
    pub pinned: bool,
    pub archived: bool,
    pub status: Status,
    pub time: String,
    /// The badge the registry gives the project (`emoji:<char>`, `file:<abs path>`, `icon:<name>`); none: its initials.
    pub icon: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    pub id: u64,
    pub project_id: u64,
    pub name: String,
    pub subtitle: String,
    pub live: bool,
    pub status: Status,
    pub time: String,
    /// Id of the rustam session whose terminal this row opens, when one is running.
    pub terminal: Option<String>,
    /// The card of a tab whose session is gone: the row is "ended" and the work area shows this.
    pub card: Option<Card>,
    /// What the bar over the terminal shows, for a row of a rustam session (copied from the session's news).
    pub own: Option<OwnState>,
    /// The Claude Code conversation this row stands for, when the store has it (what "Resume" continues).
    pub claude: Option<String>,
    /// The file of the saved conversation, when the store has it: what the reader of the work area reads.
    pub transcript: Option<std::path::PathBuf>,
    /// The process of a conversation that runs in another terminal (the live record of the store), for a row that is not a
    /// rustam session: the work area shows a card with its two actions (see `view::foreign_card`).
    pub foreign_pid: Option<u32>,
}

/// The state of a rustam session's program and how many agents and background tasks it has; for a shell, what its
/// session sees of its terminal (`shell`: at the prompt, or the command that holds it), so the bar above the terminal and
/// the row say the same words (`data::own_words`, p-crit4 B2).
#[derive(Clone, Debug, PartialEq)]
pub struct OwnState { pub state: Option<rustam_proto::ProgramState>, pub agents: usize, pub tasks: usize, pub shell: Option<rustam_proto::Activity> }

/// What the work area shows for a dead tab: the lines are final text, the buttons act on `session`.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// Id of the rustam session the tab was (the key of the row).
    pub session: String,
    pub title: String,
    pub lines: Vec<String>,
    pub can_resume: bool,
    /// No Claude Code conversation is known for the tab: "Resume session" says so (the old hub's tooltip).
    pub no_id: bool,
    /// The tab ended while this window ran (its row has the "stop" mark); otherwise it came back without a live session
    /// at the start (a dormant tab: the ring).
    pub ended: bool,
    /// The row's tooltip: the folder and the conversation (the old hub's page tooltip "cwd\nid").
    pub tip: String,
    /// What the program had on its screen when the session ended (the journal's last screen), when the journal has it: the
    /// card shows it under its buttons (`card_screen.rs` makes the picture).
    pub screen: Option<ScreenRef>,
}

/// The last screen of an ended session as the card carries it: its size in cells, its stream, and an identity that
/// changes with the session or the stream (the key of the picture that is made from it).
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenRef { pub id: u64, pub screen: std::sync::Arc<rustam_client::journal::LastScreen>, /// The font scale the tab had when it ended (1 when it is not known): the picture is drawn with it.
    pub font_scale: f64 }
impl ScreenRef {
    pub fn new(session: &str, screen: &rustam_client::journal::LastScreen) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (session, screen.cols, screen.rows, &screen.bytes).hash(&mut hasher);
        Self { id: hasher.finish(), screen: std::sync::Arc::new(screen.clone()), font_scale: 1.0 }
    }
    /// The same screen with the font scale its tab had.
    pub fn with_font_scale(self, font_scale: f64) -> Self { Self { font_scale, ..self } }
}

/// A rustam session's program waits for the owner to allow a tool: Claude Code says so itself, `state=blocked:kind=permission`
/// of its OSC 7501 with the request in `msg` ("approve Bash: kill …"), and says the next state the moment the prompt is gone —
/// allowed, refused or Esc (seen live 26.11, `work/2026-11-26-permission/reports/p-perm.md`). `what` is the request in words,
/// `order` the place of the ask among those of this window's life: a lower one began to wait earlier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionAsk { pub what: String, pub order: u64 }

#[derive(Clone, Debug, PartialEq)]
pub struct BgRow {
    pub id: u64,
    pub project_id: u64,
    pub name: String,
    pub subtitle: String,
    pub status: Status,
    pub time: String,
    /// The id of the job as `claude` knows it (what `claude attach` takes).
    pub job: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub projects: Vec<ProjectRow>,
    /// The owner's folders of projects (the registry's), in the order of their tabs (`folders.rs`).
    pub folders: Vec<rustam_data::store::Folder>,
    /// The place of the tab "All" among the folders' tabs (`rustam_data::store::tab_order`).
    pub all_at: usize,
    pub sessions: Vec<SessionRow>,
    pub background: Vec<BgRow>,
    /// Count of live background jobs over all projects.
    pub background_total: usize,
    /// The first load of the store has not come back yet.
    pub loading: bool,
    /// The registry file could not be read; projects are shown without it.
    pub note: Option<String>,
    /// Why the registry file could not be read (the parser's text): the note offers to set the file aside.
    pub registry_unreadable: Option<String>,
    /// Status of sessions run inside rustam itself, by session id. Filled from the session process in step 3.
    pub stream_status: Option<HashMap<String, Status>>,
    /// The texts the search of the project column looks through (see `search.rs`): what the rows do not carry in full.
    pub index: super::search::Index,
    /// The rows that stand for a delegate's run (`claude -p`, `codex-task` and the like: `SessionMeta.is_delegate` of the
    /// store). Saved, they are not listed among the saved conversations but under the fold "Delegate runs (N)".
    pub delegates: std::collections::HashSet<u64>,
    /// The rows that are a reader tab: the open row of a tab's saved conversation, which says "Read-only" (made by
    /// `Ui::inject_dead` and `order_tabs`). Its menu begins with "Close" (`menu.rs`), whatever the row says.
    pub readers: std::collections::HashSet<u64>,
    /// Claude Code's title of each row that is shown by a name (`SessionMeta::titled`), by the row's id: the row's
    /// tooltip and the reader's head show it under the name.
    pub titles: HashMap<u64, String>,
    /// The rustam sessions whose program waits for the owner to allow a tool, by session id (`data::permission_ask`): the
    /// red strip over the window, the red mark of their rows, the desktop notification (`permission.rs`).
    pub permission: std::collections::BTreeMap<String, PermissionAsk>,
}

pub const RECENT: usize = 8;
/// The project rows of each section: 0 pinned, 1 recent, 2 all, 3 archived. Pinned, recent and archived keep the order
/// the store gave them; "All projects" lists every project that is not archived — the pinned and recent ones too — by
/// name, as the old hub's `sections` (`sidebar.rs:105-112`). A project in Pinned or Recent therefore has two rows.
pub fn split_sections(projects: &[ProjectRow]) -> [Vec<usize>; 4] { split_sections_in(projects, |_| true) }
/// `split_sections` of the rows `keep` takes (the projects of the folder the owner chose): the same sections in the same
/// order, "Recent" being the first `RECENT` of the rows kept. The indices are those of `projects`.
pub fn split_sections_in(projects: &[ProjectRow], keep: impl Fn(&ProjectRow) -> bool) -> [Vec<usize>; 4] {
    let mut out: [Vec<usize>; 4] = Default::default();
    for (i, p) in projects.iter().enumerate() {
        if !keep(p) { continue; }
        if p.archived { out[3].push(i); continue; }
        if p.pinned { out[0].push(i); } else if out[1].len() < RECENT { out[1].push(i); }
        out[2].push(i);
    }
    out[2].sort_by_cached_key(|&i| projects[i].name.to_lowercase());
    out
}

impl Model {
    /// The tabs of this window in the project `id`: running and ended sessions, cards of dead tabs, readers.
    pub fn project_tabs(&self, id: u64) -> impl Iterator<Item = &SessionRow> {
        self.sessions.iter().filter(move |s| s.project_id == id && (s.terminal.is_some() || s.card.is_some() || self.readers.contains(&s.id)))
    }
    pub fn loading() -> Self { Self { loading: true, ..Self::default() } }
    pub fn sample() -> Self {
        let projects: Vec<ProjectRow> = (0..40).map(|i| ProjectRow {
            id: i,
            name: if i == 0 { "Rustam".into() } else { format!("Project {}", i + 1) },
            path: format!("~/work/project-{}", i + 1),
            dir: std::path::PathBuf::new(),
            subtitle: if i == 0 { "Window shell and sessions".into() } else { format!("Sample workspace {}", i + 1) },
            summary: if i == 0 { "Window shell and sessions".into() } else { format!("Sample workspace {}", i + 1) },
            key_files: Vec::new(),
            pinned: i < 4,
            archived: false,
            status: match i % 7 { 0 => Status::Working, 1 => Status::Blocked, 2 => Status::Done, 3 => Status::Gone, _ => Status::Idle },
            time: format!("{}h", i + 1),
            icon: match i { 0 => Some("emoji:🦊".into()), 1 => Some("emoji:🔥".into()), 2 => Some("file:/nonexistent/rustam-sample-icon.png".into()), _ => None },
        }).collect();
        let sessions = (0..12).map(|i| {
            let status = match i { 0..=2 => Status::Working, 3 => Status::Blocked, 4..=5 => Status::Done, 6 => Status::Gone, _ => Status::Idle };
            SessionRow {
                id: i,
                project_id: 0,
                name: format!("Session {}", i + 1),
                subtitle: if i < 3 { "Working".into() } else { "Conversation".into() },
                live: status != Status::Gone,
                status,
                time: format!("{}m", (i + 1) * 7),
                terminal: None,
                card: None,
                own: None,
                claude: None,
                transcript: None,
                foreign_pid: None,
            }
        }).collect::<Vec<_>>();
        // One saved conversation whose transcript is made in memory (`reader::sample_transcript`), for the reader.
        let mut sessions = sessions;
        sessions.push(SessionRow { id: 12, project_id: 0, name: "Sample conversation".into(), subtitle: "Reader sample".into(), live: false, status: Status::Gone, time: "1d".into(), terminal: None, card: None, own: None, claude: None, transcript: Some(super::reader::sample_conversation_path()), foreign_pid: None });
        // Three tabs of rustam sessions without a process behind them: a running one (the bar over its terminal), one whose
        // program ended while its session keeps the screen (the "Session ended" strip, the stop mark) and a dormant one
        // that came back without a session (its card, the ring).
        // The running one has the sample's transcript, so its "Read transcript" opens a reader tab.
        let own = |state| Some(OwnState { state: Some(state), agents: 0, tasks: 0, shell: None });
        sessions.push(SessionRow { id: 13, project_id: 0, name: "Sample tab".into(), subtitle: super::data::program_words(Some(&rustam_proto::ProgramState::Running)), live: true, status: Status::Idle, time: String::new(), terminal: Some(super::reader::sample_tab_session()), card: None, own: own(rustam_proto::ProgramState::Running), claude: Some("sample-conversation-13".into()), transcript: Some(super::reader::sample_conversation_path()), foreign_pid: None });
        sessions.push(SessionRow { id: 14, project_id: 0, name: "Ended tab".into(), subtitle: super::data::ENDED.into(), live: true, status: Status::Gone, time: String::new(), terminal: Some("sample-ended".into()), card: None, own: own(rustam_proto::ProgramState::Exited { code: Some(0), signal: None }), claude: Some("sample-conversation-14".into()), transcript: None, foreign_pid: None });
        let card = Card { session: "sample-dormant".into(), title: "Dormant tab".into(), lines: vec!["program: claude".into(), "folder: ~/work/project-1".into(), "no records in the journal".into()], can_resume: false, no_id: true, ended: false, tip: "~/work/project-1".into(),
            screen: Some(ScreenRef::new("sample-dormant", &rustam_client::journal::LastScreen { cols: 80, rows: 24, bytes: b"\x1b[2J\x1b[H$ claude --resume sample\r\n\x1b[31mNo conversation found with that id\x1b[0m\r\nPress any key to close\r\n".to_vec() })) };
        sessions.push(SessionRow { id: 15, project_id: 0, name: "Dormant tab".into(), subtitle: super::data::ENDED.into(), live: true, status: Status::Gone, time: String::new(), terminal: None, card: Some(card), own: None, claude: None, transcript: None, foreign_pid: None });
        let background = (0..2).map(|i| BgRow {
            id: i,
            project_id: 0,
            name: format!("Background {}", i + 1),
            subtitle: "Background".into(),
            status: Status::Idle,
            time: format!("{}m", (i + 1) * 12),
            job: format!("bg-{i}"),
        }).collect();
        let index = super::search::Index {
            projects: projects.iter().map(|p: &ProjectRow| super::search::ProjectText { id: p.id, name: p.name.clone(), path: p.path.clone(), title: String::new(), summary: p.summary.clone(), tags: if p.id.is_multiple_of(5) { vec!["demo".into()] } else { Vec::new() } }).collect(),
            sessions: sessions.iter().map(|s: &SessionRow| super::search::SessionText { id: s.id, project_id: s.project_id, name: s.name.clone(), title: s.name.clone(), first_prompt: format!("Please look at sample task {}", s.id + 1) }).collect(),
        };
        // The saved conversation is shown by a name and has Claude Code's title too (the reader's head shows both).
        let titles = [(12, "Explain the reader of the sample".to_owned())].into();
        Self { projects, sessions, background, background_total: 2, index, titles, ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: u64, pinned: bool, archived: bool) -> ProjectRow {
        ProjectRow { id, name: id.to_string(), path: String::new(), dir: std::path::PathBuf::new(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned, archived, status: Status::Gone, time: String::new(), icon: None }
    }
    /// A tab whose program ended and a dormant tab say one word in their subtitle, the word of the data's rows
    /// (`data::ENDED`): not "Ended" in one place and "ended" in another.
    #[test]
    fn ended_tabs_of_the_sample_say_the_one_word_of_the_data() {
        let model = Model::sample();
        let subtitle = |id: u64| model.sessions.iter().find(|s| s.id == id).map(|s| s.subtitle.as_str());
        assert_eq!((subtitle(14), subtitle(15)), (Some(super::super::data::ENDED), Some(super::super::data::ENDED)));
        assert_eq!(super::super::data::program_words(Some(&rustam_proto::ProgramState::Exited { code: None, signal: None })), super::super::data::ENDED);
        assert!(model.sessions.iter().all(|s| s.subtitle != "Ended"));
    }
    /// The sample's running tab says what the data's row of a running rustam session says (`data::program_words`).
    #[test]
    fn the_running_tab_of_the_sample_says_the_word_of_the_data() {
        let model = Model::sample();
        let row = model.sessions.iter().find(|s| s.id == 13).expect("the sample tab");
        assert_eq!(row.subtitle, super::super::data::program_words(Some(&rustam_proto::ProgramState::Running)));
    }
    #[test]
    fn sections_keep_store_order_and_split_recent_all_archive() {
        let mut rows = vec![row(0, true, false), row(1, true, true)];
        rows.extend((2..14).map(|i| row(i, false, false)));
        rows.push(row(14, false, true));
        let [pinned, recent, all, archived] = split_sections(&rows);
        assert_eq!(pinned, vec![0]);
        assert_eq!(recent, (2..10).collect::<Vec<_>>());
        // every project that is not archived, by name ("10" < "11" < … < "2" < "3": the names are the ids as text)
        let mut by_name: Vec<usize> = [0].into_iter().chain(2..14).collect();
        by_name.sort_by_key(|i| i.to_string());
        assert_eq!(all, by_name);
        assert_eq!(archived, vec![1, 14]);
    }
    #[test]
    fn all_projects_sorts_by_name_without_case() {
        let mut rows = vec![row(0, true, false), row(1, false, false), row(2, false, false)];
        for (r, name) in rows.iter_mut().zip(["beta", "Gamma", "alpha"]) { r.name = name.into(); }
        assert_eq!(split_sections(&rows)[2], vec![2, 0, 1], "alpha, beta, Gamma: the pinned and recent ones too");
    }
}
