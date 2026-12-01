//! Where a message of the conversation stands in the terminal's lines (`TermCore::all_lines`).
//!
//! How Claude Code draws a finished turn into the terminal (recorded from 2.1.322 in a bare pty, `claude_chat_2_1_322.bin`,
//! with `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` as rustam's sessions run it): the user's turn as "❯ text" (a shell line
//! as "! line"), each answer and each tool call as "● text" ("● Bash(ls …)"), a tool's output as "⎿ text"; the rest of a
//! long one goes on the next lines, indented. Its markdown is drawn, not shown: backticks, stars and hashes go. So a
//! message is known by its sign and by the first letters and digits of its text (`KEY`), nothing else.
//!
//! The same words can stand in the terminal more than once (a short answer, a reply said twice, the whole conversation
//! drawn again after a resize): the place is found from the end. The newest turns of the user and the answers are matched
//! first, each above the one after it, down to the clicked message, which is looked for above them all.
use rustam_data::store::transcript::Role;

/// How many letters and digits of a message's start tell it.
const KEY: usize = 40;
/// The most lines a found message is marked over (its first lines; the rest of a long answer is under them).
const MARK_LINES: usize = 8;

/// The sign Claude Code draws a message with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sign { User, Said, Output }

fn sign_of(role: Role) -> Option<Sign> {
    match role {
        Role::User => Some(Sign::User),
        Role::Assistant | Role::Tool => Some(Sign::Said),
        Role::ToolResult | Role::Output => Some(Sign::Output),
        Role::Thinking | Role::System | Role::Summary => None,
    }
}
fn line_sign(c: char) -> Option<Sign> {
    match c {
        '❯' | '>' | '!' => Some(Sign::User),
        '●' | '⏺' => Some(Sign::Said),
        '⎿' => Some(Sign::Output),
        _ => None,
    }
}
/// The letters and digits of `text`, lower case, at most `KEY`.
fn key_of<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts.into_iter().flat_map(str::chars).filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).take(KEY).collect()
}
/// The key of a message as the transcript has it: a tool call's "⚙ name — summary" is drawn "● name(summary)".
fn message_key(role: Role, text: &str) -> String {
    let text = if role == Role::Tool { text.trim_start_matches('⚙') } else { text };
    key_of([text])
}

/// Why a message has no place in the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Claude Code does not draw this kind of message (thinking, its notes, a summary).
    NotDrawn,
    /// It is not in the terminal's lines: they begin after it (the history is shorter than the conversation, the
    /// conversation was resumed, cleared or compacted), or it was drawn folded ("Read 3 files").
    NotFound,
}

/// The rows of the terminal a message stands on: its first row and the last row marked with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place { pub first: usize, pub last: usize }

/// A line drawn with a sign: its index, its sign and the key of its text with the indented lines under it.
struct Mark { line: usize, sign: Sign, key: String }

/// The program's lines in the terminal's rows (`TermCore::all_lines`: each row's text and whether it goes on in the next):
/// the rows a line was soft-wrapped over are joined again, since a terminal made narrower after Claude Code drew a turn
/// rewraps it at its own width, and the start of the turn's text is no longer on its first row. Each line with the
/// range of its rows.
fn joined(rows: &[(String, bool)]) -> (Vec<String>, Vec<(usize, usize)>) {
    let (mut lines, mut spans) = (Vec::new(), Vec::new());
    let mut at = 0;
    while at < rows.len() {
        let (first, mut text) = (at, String::new());
        while at < rows.len() {
            let (row, wraps) = &rows[at];
            text.push_str(row);
            at += 1;
            if !wraps { break; }
        }
        lines.push(text);
        spans.push((first, at - 1));
    }
    (lines, spans)
}

fn marks(lines: &[String]) -> Vec<Mark> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let Some(first) = trimmed.chars().next() else { continue };
        let Some(sign) = line_sign(first) else { continue };
        let rest = &trimmed[first.len_utf8()..];
        let mut parts = vec![rest];
        parts.extend(continued(lines, i).map(|k| lines[k].as_str()));
        out.push(Mark { line: i, sign, key: key_of(parts) });
    }
    out
}
/// The lines that go on the message drawn at `line`: indented, not blank, without a sign of their own.
fn continued(lines: &[String], line: usize) -> impl Iterator<Item = usize> + '_ {
    (line + 1..lines.len()).take_while(move |&k| {
        let l = &lines[k];
        let trimmed = l.trim_start();
        !trimmed.is_empty() && l.len() != trimmed.len() && trimmed.chars().next().and_then(line_sign).is_none()
    })
}

/// The place of message `target` of `messages` (the conversation's blocks in order, each its kind and text) in the
/// terminal's `rows`.
pub fn find(rows: &[(String, bool)], messages: &[(Role, &str)], target: usize) -> Result<Place, Missing> {
    let Some(&(role, text)) = messages.get(target) else { return Err(Missing::NotFound) };
    let (Some(sign), key) = (sign_of(role), message_key(role, text)) else { return Err(Missing::NotDrawn) };
    if key.is_empty() { return Err(Missing::NotFound); }
    let (lines, spans) = joined(rows);
    let lines = lines.as_slice();
    let marks = marks(lines);
    let fits = |mark: &Mark, sign: Sign, key: &str| mark.sign == sign && mark.key.starts_with(key);
    // The newest turns and answers after the target, each above the one after it: the target is above them all.
    let mut bound = marks.len();
    for &(role, text) in messages[target + 1..].iter().rev() {
        if !matches!(role, Role::User | Role::Assistant) { continue; }
        let key = message_key(role, text);
        let Some(sign) = sign_of(role).filter(|_| !key.is_empty()) else { continue };
        if let Some(k) = marks[..bound].iter().rposition(|m| fits(m, sign, &key)) { bound = k; }
    }
    let k = marks[..bound].iter().rposition(|m| fits(m, sign, &key)).ok_or(Missing::NotFound)?;
    let first = marks[k].line;
    let last = continued(lines, first).last().unwrap_or(first);
    let first_row = spans[first].0;
    Ok(Place { first: first_row, last: spans[last].1.min(first_row + MARK_LINES - 1) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code 2.1.322 in a 100×30 pty: three turns of the user, a shell command between, then (at the end of the
    /// recording) the whole conversation drawn again.
    const RECORDING: &[u8] = include_bytes!("claude_chat_2_1_322.bin");
    const FIRST: &str = "Please answer in one short sentence: what is two plus two? This request is long on purpose so that it wraps in the terminal.";
    const SECOND: &str = "Use the Bash tool to run: ls /tmp/rustam-conv-rec — then tell me how many entries it printed.";
    /// The blocks of the recorded conversation's transcript, as `transcript::read` gives them.
    fn messages() -> Vec<(Role, &'static str)> {
        vec![(Role::User, FIRST), (Role::Assistant, "4"), (Role::User, SECOND), (Role::Tool, "⚙ Bash — ls /tmp/rustam-conv-rec"),
            (Role::ToolResult, "p1"), (Role::Assistant, "`ls /tmp/rustam-conv-rec` printed 1 entry: `p1`."), (Role::User, "Now say goodbye in three words."),
            (Role::Assistant, "Goodbye, see you!"), (Role::Thinking, "the user wants a goodbye")]
    }
    /// The recording fed into a core of its own size (100×30), then the core resized to `cols` (the core reflows its lines).
    fn screen_rows(cols: u16, rows: u16) -> Vec<(String, bool)> {
        let mut core = rustam_term::TermCore::new(100, 30, 10_000, crate::term::palette::palette());
        core.feed(RECORDING);
        core.resize(cols, rows);
        core.all_lines()
    }
    /// The rows' texts, and the rows for `find`.
    fn screen_lines(cols: u16, rows: u16) -> (Vec<String>, Vec<(String, bool)>) {
        let rows = screen_rows(cols, rows);
        (rows.iter().map(|(text, _)| text.clone()).collect(), rows)
    }

    #[test]
    fn each_turn_is_found_on_its_newest_drawing_with_its_wrapped_lines() {
        let (lines, rows) = screen_lines(100, 30);
        let messages = messages();
        let place = find(&rows, &messages, 0).expect("the first turn is in the terminal");
        assert!(lines[place.first].trim_start().starts_with('❯') && lines[place.first].contains("Please answer"), "{:?}", lines[place.first]);
        assert!(lines[place.last].contains("wraps in the terminal"), "the wrapped line is marked too: {:?}", &lines[place.first..=place.last]);
        // The conversation is drawn twice in the recording: the newest drawing is the one shown.
        let drawn: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.contains("Please answer in one short")).map(|(i, _)| i).collect();
        assert_eq!(drawn.last(), Some(&place.first), "{drawn:?}");
        let second = find(&rows, &messages, 2).unwrap();
        assert!(lines[second.first].contains("Use the Bash tool") && second.first > place.first);
        let answer = find(&rows, &messages, 5).unwrap();
        assert!(lines[answer.first].trim_start().starts_with('●') && lines[answer.first].contains("printed 1 entry"), "{:?}", lines[answer.first]);
        let four = find(&rows, &messages, 1).unwrap();
        assert!(four.first > place.first && four.first < second.first, "the short answer «4» is the one between its turns: {four:?}");
        let last = find(&rows, &messages, 7).unwrap();
        assert!(lines[last.first].contains("Goodbye"));
    }

    #[test]
    fn what_claude_code_does_not_draw_or_drew_folded_says_so() {
        let rows = screen_rows(100, 30);
        let messages = messages();
        assert_eq!(find(&rows, &messages, 8), Err(Missing::NotDrawn), "thinking");
        // The command was drawn folded ("Listed 1 directory"): its own line is not there.
        assert_eq!(find(&rows, &messages, 3), Err(Missing::NotFound));
        // A conversation whose start the terminal does not hold (resumed, cleared): not found, never another line.
        let mut resumed = messages.clone();
        resumed.insert(0, (Role::User, "an older turn from before the resume"));
        assert_eq!(find(&rows, &resumed, 0), Err(Missing::NotFound));
        assert!(find(&[], &messages, 0).is_err());
    }

    /// A terminal made so narrow after the turn was drawn (the chat panel opened beside it) that the first row of the
    /// turn holds less than its key: the rows it was rewrapped over are read as the one line Claude Code drew.
    #[test]
    fn a_turn_rewrapped_narrower_than_its_key_is_found_on_its_rows() {
        let (lines, rows) = screen_lines(40, 30);
        let place = find(&rows, &messages(), 0).expect("found at 40 columns");
        assert!(lines[place.first].starts_with("❯ Please answer"), "{:?}", lines[place.first]);
        assert!(place.last > place.first, "the rows it goes on over are marked too");
        let last = find(&rows, &messages(), 7).expect("the last answer");
        assert!(lines[last.first].contains("Goodbye"));
    }

    /// A terminal made narrower after the turn was drawn wraps it over more lines: it is found and marked all the same.
    #[test]
    fn a_narrow_terminal_finds_the_same_turn() {
        let (lines, rows) = screen_lines(60, 30);
        let place = find(&rows, &messages(), 0).expect("found at 60 columns");
        assert!(lines[place.first].contains("Please answer"));
    }
}
