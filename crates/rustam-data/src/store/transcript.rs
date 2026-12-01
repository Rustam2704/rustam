use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{fs::File, io::{self, BufRead, BufReader}, path::{Path, PathBuf}};

/// `Output`: what Claude Code writes in the user's place as the output of a shell line (`!`) or of a slash command.
/// `Thinking`: the assistant's thinking, when the record keeps its text. New kinds go last: a kind's number is its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role { User, Assistant, Tool, ToolResult, System, Summary, Output, Thinking }
#[derive(Clone, Debug)]
pub struct Block { pub role: Role, pub time: Option<DateTime<Utc>>, pub text: String }
#[derive(Debug)]
pub struct Transcript { pub blocks: Vec<Block>, pub previous: Option<PathBuf>, pub truncated: bool, pub total_lines: usize }

/// `input` without its `<system-reminder>…</system-reminder>` blocks (an unclosed one takes the rest).
pub(super) fn strip_reminders(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("<system-reminder>") {
        out.push_str(&rest[..start]);
        rest = &rest[start + "<system-reminder>".len()..];
        let Some(end) = rest.find("</system-reminder>") else { return out; };
        rest = &rest[end + "</system-reminder>".len()..];
    }
    out.push_str(rest);
    out
}
/// A user turn without the `<pasted_content id="…">` and `</pasted_content>` tags Claude Code wraps a paste in: the paste
/// reads as the text the user put in.
fn unwrap_pastes(text: String) -> String {
    const OPEN: &str = "<pasted_content";
    if !text.contains(OPEN) { return text; }
    let text = text.replace("</pasted_content>", "");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        // Only the tag itself (`<pasted_content>` or `<pasted_content id=…>`), not a longer word that begins the same.
        let Some(end) = after.starts_with([' ', '>']).then(|| after.find('>')).flatten() else {
            out.push_str(&rest[..start + OPEN.len()]);
            rest = after;
            continue;
        };
        out.push_str(&rest[..start]);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}
/// Text without the terminal's control sequences a program's output keeps (the colours of `/compact`'s note, `\x1b[2m`):
/// a CSI sequence (`ESC [`, its parameters, its final byte), an OSC one (`ESC ]` up to BEL or `ESC \`), any other `ESC x`.
/// Nothing on the page draws them, and shown as they are they are noise in the text.
fn strip_escapes(text: String) -> String {
    if !text.contains('\x1b') { return text; }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' { out.push(c); continue; }
        match chars.next() {
            Some('[') => { for c in chars.by_ref() { if ('\x40'..='\x7e').contains(&c) { break; } } }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' { break; }
                    if c == '\x1b' { chars.next_if_eq(&'\\'); break; }
                }
            }
            _ => {}
        }
    }
    out
}
/// How the turns begin that Claude Code writes into a conversation in the user's place: the end of a background task,
/// a reminder, a slash command with its output, a shell line with its output.
pub(super) const SERVICE: [&str; 6] = ["<task-notification", "<system-reminder", "<command-name", "<command-message", "<local-command-", "<bash-"];
/// Whether a user turn is Claude Code's own record (`SERVICE`): the one rule of the list's titles and of the reader.
pub(super) fn is_service_record(text: &str) -> bool {
    let begins = text.trim_start();
    SERVICE.iter().any(|tag| begins.starts_with(tag))
}
/// The inside of the first `<name>…</name>` of `text`.
fn tag_inside<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let from = text.find(&open)? + open.len();
    let len = text[from..].find(&format!("</{name}>"))?;
    Some(&text[from..from + len])
}
/// What the reader shows of a user turn (its `<system-reminder>` blocks already taken away), and as whose: the text itself, the
/// user's; a slash command as the command with its arguments, and a shell line as `! line`, as the user typed them; the output of
/// a local command or of a shell line as its text, `Output` (a shell line's stdout, then its stderr on the next line); nothing for
/// the notes that are only Claude Code's (a finished background task, the caveat before a command, an empty output).
fn user_text(text: &str) -> Option<(Role, String)> {
    if !is_service_record(text) { return Some((Role::User, text.to_owned())); }
    let begins = text.trim_start();
    if begins.starts_with("<task-notification") || begins.starts_with("<local-command-caveat") { return None; }
    if let Some(name) = tag_inside(begins, "command-name") {
        let args = tag_inside(begins, "command-args").unwrap_or("").trim();
        return Some((Role::User, if args.is_empty() { name.trim().to_owned() } else { format!("{} {args}", name.trim()) }));
    }
    if begins.starts_with("<local-command-") {
        let out = tag_inside(begins, "local-command-stdout").or_else(|| tag_inside(begins, "local-command-stderr"))?.trim();
        return (!out.is_empty()).then(|| (Role::Output, out.to_owned()));
    }
    if let Some(line) = tag_inside(begins, "bash-input") {
        let line = line.trim();
        return (!line.is_empty()).then(|| (Role::User, format!("! {line}")));
    }
    if begins.starts_with("<bash-stdout") || begins.starts_with("<bash-stderr") {
        // The output keeps the indent of its first line; only the blank lines around it go.
        let part = |name| tag_inside(begins, name).map(|s| s.trim_end().trim_start_matches(['\n', '\r'])).filter(|s| !s.is_empty());
        let out = [part("bash-stdout"), part("bash-stderr")].into_iter().flatten().collect::<Vec<_>>().join("\n");
        return (!out.is_empty()).then_some((Role::Output, out));
    }
    if let Some(message) = tag_inside(begins, "command-message") { return Some((Role::User, format!("/{}", message.trim()))); }
    Some((Role::User, text.to_owned()))
}
fn previous_path(text: &str) -> Option<PathBuf> {
    if !text.contains("This session is being continued from a previous conversation") { return None; }
    for (i, c) in text.char_indices() {
        if c != '/' { continue; }
        let candidate: String = text[i..].chars().take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '`')).collect();
        if let Some(end) = candidate.find(".jsonl") { return Some(PathBuf::from(&candidate[..end + 6])); }
    }
    None
}
fn result_text(v: &Value) -> String {
    if let Some(s) = v.as_str() { return s.to_owned(); }
    v.as_array().map(|items| items.iter().filter(|v| v.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|v| v.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}
fn tool_summary(input: &Value) -> String {
    let value = ["command", "file_path", "pattern", "description", "prompt"].iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .map(str::to_owned).unwrap_or_else(|| input.to_string());
    value.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect()
}
pub fn read(path: &Path, max_blocks: usize) -> io::Result<Transcript> { read_from(BufReader::new(File::open(path)?), max_blocks) }
/// The records of the last `bytes` of a file longer than that, from its first whole line: the newest messages of a long
/// conversation, read in a moment while the whole file is read after them. `None`: the file is not longer than `bytes`
/// (its whole read is as quick). A record that needs one before it to be read (none does today) reads as it can.
pub fn read_end(path: &Path, bytes: u64) -> io::Result<Option<Transcript>> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len <= bytes { return Ok(None); }
    file.seek(SeekFrom::Start(len - bytes))?;
    let mut reader = BufReader::new(file);
    // The cut lands inside a record: its rest is passed over.
    let mut skipped = Vec::new();
    reader.read_until(b'\n', &mut skipped)?;
    read_from(reader, usize::MAX).map(Some)
}
/// `read` of records that are not in a file (the sample conversation of `--sample` is made of them).
pub fn read_from(mut reader: impl BufRead, max_blocks: usize) -> io::Result<Transcript> {
    let mut parse = Parse::new(max_blocks);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        parse.line(&line);
        line.clear();
    }
    Ok(parse.result)
}

/// The one reading of a transcript's records: each line (one JSON record) gives its blocks in the order they come. The
/// whole read (`read_from`) and the follow of a growing file (`Tail`) are both made of it.
pub struct Parse { result: Transcript, max_blocks: usize }
impl Parse {
    pub fn new(max_blocks: usize) -> Self { Self { result: Transcript { blocks: Vec::new(), previous: None, truncated: false, total_lines: 0 }, max_blocks } }
    /// One record of the file (with or without its line end).
    pub fn line(&mut self, line: &[u8]) {
        let result = &mut self.result;
        result.total_lines += 1;
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        let time = v.get("timestamp").and_then(Value::as_str).and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|t| t.with_timezone(&Utc));
        let max_blocks = self.max_blocks;
        let mut push = |role, text: String| {
            if text.trim().is_empty() { return; }
            // interior NUL bytes (tool output sometimes carries them) are shown as the visible symbol U+2400, since text widgets cannot take them
            let text = if text.contains('\0') { text.replace('\0', "\u{2400}") } else { text };
            let text = strip_escapes(text);
            // A program's output — a tool's result, a shell line's or a local command's (`Output`) — is cut by one rule.
            let text = if matches!(role, Role::ToolResult | Role::Output) && text.chars().count() > 2000 {
                let more = text.chars().count() - 2000;
                format!("{}… ({more} more chars)", text.chars().take(2000).collect::<String>())
            } else { text };
            if result.blocks.len() < max_blocks { result.blocks.push(Block { role, time, text }); }
            else { result.truncated = true; }
        };
        // A user record Claude Code wrote itself (`isMeta`: a skill's text, a reminder) is its note, not the user's turn;
        // the summary a compaction leaves as a user record is the summary of what was before.
        let meta = v.get("isMeta").and_then(Value::as_bool) == Some(true);
        let compact = v.get("isCompactSummary").and_then(Value::as_bool) == Some(true);
        let user_turn = |previous: &mut Option<PathBuf>, text: &str, push: &mut dyn FnMut(Role, String)| {
            let text = unwrap_pastes(strip_reminders(text));
            if previous.is_none() { *previous = previous_path(&text); }
            match user_text(&text) {
                Some((Role::User, text)) if compact => push(Role::Summary, text),
                Some((Role::User, text)) if meta => push(Role::System, text),
                Some((role, text)) => push(role, text),
                None => {}
            }
        };
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                let content = v.pointer("/message/content");
                let mut previous = result.previous.take();
                if let Some(s) = content.and_then(Value::as_str) {
                    user_turn(&mut previous, s, &mut push);
                } else if let Some(items) = content.and_then(Value::as_array) {
                    let mut user = String::new();
                    let mut results = Vec::new();
                    for item in items {
                        match item.get("type").and_then(Value::as_str) {
                            Some("text") => { if let Some(t) = item.get("text").and_then(Value::as_str) { if !user.is_empty() { user.push('\n'); } user.push_str(t); } }
                            Some("image") => { if !user.is_empty() { user.push('\n'); } user.push_str("[image]"); }
                            Some("tool_result") => results.push(result_text(&item["content"])),
                            _ => {}
                        }
                    }
                    user_turn(&mut previous, &user, &mut push);
                    for text in results { push(Role::ToolResult, text); }
                }
                result.previous = previous;
            }
            Some("assistant") => {
                if let Some(items) = v.pointer("/message/content").and_then(Value::as_array) {
                    for item in items {
                        match item.get("type").and_then(Value::as_str) {
                            Some("text") => push(Role::Assistant, item.get("text").and_then(Value::as_str).unwrap_or("").to_owned()),
                            // The thinking's text, when the record keeps it (newer Claude Code keeps only its signature).
                            Some("thinking") => push(Role::Thinking, item.get("thinking").and_then(Value::as_str).unwrap_or("").to_owned()),
                            Some("tool_use") => push(Role::Tool, format!("⚙ {} — {}", item.get("name").and_then(Value::as_str).unwrap_or("Tool"), tool_summary(&item["input"]))),
                            _ => {}
                        }
                    }
                }
            }
            Some("summary") => push(Role::Summary, v.get("summary").and_then(Value::as_str).unwrap_or("").to_owned()),
            // A slash command and its output are `system` records of the subtype `local_command` in newer Claude Code:
            // they go through the same rule as when they were user turns (`user_text`); any other `system` record, a
            // service tag or not, is Claude Code's note.
            Some("system") => {
                let text = v.get("content").and_then(Value::as_str).unwrap_or("");
                let command = v.get("subtype").and_then(Value::as_str) == Some("local_command") && is_service_record(text);
                if command { if let Some((role, text)) = user_text(text) { push(role, text); } }
                else { push(Role::System, text.chars().take(300).collect()); }
            }
            _ => {}
        }
    }
    pub fn result(self) -> Transcript { self.result }
}

/// The follow of a transcript that grows (Claude Code appends a record a line): each `more` reads what was added since the
/// last one and gives its blocks. A record not ended by its line end yet waits for the rest. A file shorter than what was
/// read (written anew) is read again from its start: `More::Anew`.
pub struct Tail { path: PathBuf, offset: u64, partial: Vec<u8>, parse: Parse }
/// What a `Tail::more` read.
#[derive(Debug)]
pub enum More { Added(Vec<Block>), Anew(Transcript) }
impl Tail {
    pub fn new(path: PathBuf, max_blocks: usize) -> Self { Self { path, offset: 0, partial: Vec::new(), parse: Parse::new(max_blocks) } }
    pub fn path(&self) -> &Path { &self.path }
    /// The blocks added since the last call (the first call: the whole file as `Anew`).
    pub fn more(&mut self) -> io::Result<More> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        let anew = self.offset == 0 || len < self.offset;
        if anew { self.offset = 0; self.partial.clear(); self.parse = Parse::new(self.parse.max_blocks); }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(len - self.offset).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        let mut rest = bytes.as_slice();
        while let Some(end) = rest.iter().position(|&b| b == b'\n') {
            if self.partial.is_empty() { self.parse.line(&rest[..end]); } else {
                self.partial.extend_from_slice(&rest[..end]);
                let line = std::mem::take(&mut self.partial);
                self.parse.line(&line);
            }
            rest = &rest[end + 1..];
        }
        self.partial.extend_from_slice(rest);
        // The window keeps the blocks: the tail keeps only how far it read.
        let blocks = std::mem::take(&mut self.parse.result.blocks);
        if anew {
            let t = &self.parse.result;
            return Ok(More::Anew(Transcript { blocks, previous: t.previous.clone(), truncated: t.truncated, total_lines: t.total_lines }));
        }
        Ok(More::Added(blocks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(lines: &[&str], max: usize) -> Transcript {
        let dir = crate::test_dir::TestDir::new("transcript", std::thread::current().name().unwrap_or("sample"));
        let path = dir.join("sample.jsonl");
        std::fs::write(&path, lines.join("\n")).unwrap();
        read(&path, max).unwrap()
    }
    #[test] fn string_user() { let t=sample(&[r#"{"type":"user","message":{"content":"hello"}}"#], 10); assert_eq!(t.blocks[0].text,"hello"); }
    #[test] fn array_and_result() { let t=sample(&[r#"{"type":"user","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_result","content":[{"type":"text","text":"done"}]}]}}"#],10); assert!(t.blocks.iter().any(|b| b.role==Role::ToolResult && b.text=="done")); }
    #[test] fn assistant_tool() { let t=sample(&[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"},{"type":"tool_use","name":"Bash","input":{"command":"ls -la"}}]}}"#],10); assert_eq!(t.blocks[1].text,"⚙ Bash — ls -la"); }
    #[test] fn reminder() { let t=sample(&[r#"{"type":"user","message":{"content":"before <system-reminder>\nsecret\n</system-reminder> after"}}"#],10); assert!(!t.blocks[0].text.contains("secret")); }
    fn user_blocks(text: &str) -> Vec<String> {
        let line = serde_json::json!({"type": "user", "message": {"content": text}}).to_string();
        sample(&[line.as_str()], 10).blocks.iter().filter(|b| b.role == Role::User).map(|b| b.text.clone()).collect()
    }
    #[test] fn a_command_record_is_the_command_with_its_arguments() {
        assert_eq!(user_blocks("<command-message>model</command-message>\n<command-name>/model</command-name>\n<command-args>opus</command-args>"), ["/model opus"]);
    }
    #[test] fn a_command_record_without_arguments_is_the_command() {
        assert_eq!(user_blocks("<command-name>/exit</command-name>\n            <command-message>exit</command-message>\n            <command-args></command-args>"), ["/exit"]);
    }
    fn blocks_of(text: &str) -> Vec<(Role, String)> {
        let line = serde_json::json!({"type": "user", "message": {"content": text}}).to_string();
        sample(&[line.as_str()], 10).blocks.iter().map(|b| (b.role, b.text.clone())).collect()
    }
    #[test] fn the_output_of_a_local_command_is_its_text_without_tags() {
        assert_eq!(blocks_of("<local-command-stdout>See ya!</local-command-stdout>"), [(Role::Output, "See ya!".to_owned())]);
        assert_eq!(blocks_of("<local-command-stderr>no such file</local-command-stderr>"), [(Role::Output, "no such file".to_owned())]);
    }
    #[test] fn a_paste_reads_as_its_text_without_its_tags() {
        assert_eq!(user_blocks("Look at this:\n<pasted_content id=\"a1b2\">line one\nline two</pasted_content>\nand this <pasted_content>x</pasted_content>"),
            ["Look at this:\nline one\nline two\nand this x"]);
        // A word that only begins like the tag stays.
        assert_eq!(user_blocks("<pasted_contents> stays"), ["<pasted_contents> stays"]);
    }
    #[test] fn terminal_colours_in_an_output_are_taken_away() {
        assert_eq!(blocks_of("<local-command-stdout>\u{1b}[2mCompacted (ctrl+o to see full summary)\u{1b}[22m</local-command-stdout>"),
            [(Role::Output, "Compacted (ctrl+o to see full summary)".to_owned())]);
        let record = serde_json::json!({"type": "system", "subtype": "local_command",
            "content": "<local-command-stdout>\u{1b}[1;31mred\u{1b}[0m \u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\ done</local-command-stdout>"}).to_string();
        let t = sample(&[record.as_str()], 10);
        assert_eq!(t.blocks.iter().map(|b| (b.role, b.text.as_str())).collect::<Vec<_>>(), [(Role::Output, "red link done")]);
    }
    #[test] fn a_shell_line_is_the_users_as_typed() {
        assert_eq!(blocks_of("<bash-input>ls -la</bash-input>"), [(Role::User, "! ls -la".to_owned())]);
    }
    #[test] fn the_output_of_a_shell_line_is_its_stdout_then_its_stderr() {
        assert_eq!(blocks_of("<bash-stdout>  a.txt\nb.txt\n</bash-stdout><bash-stderr></bash-stderr>"), [(Role::Output, "  a.txt\nb.txt".to_owned())]);
        assert_eq!(blocks_of("<bash-stdout></bash-stdout><bash-stderr>ls: cannot access 'x'</bash-stderr>"), [(Role::Output, "ls: cannot access 'x'".to_owned())]);
        assert_eq!(blocks_of("<bash-stdout>one\n</bash-stdout><bash-stderr>two\n</bash-stderr>"), [(Role::Output, "one\ntwo".to_owned())]);
        assert!(blocks_of("<bash-stdout></bash-stdout><bash-stderr></bash-stderr>").is_empty());
    }
    #[test] fn an_empty_output_and_the_notes_of_claude_code_are_not_shown() {
        assert!(blocks_of("<local-command-stdout></local-command-stdout>").is_empty());
        assert!(user_blocks("<local-command-caveat>Caveat: the messages below were generated by the user</local-command-caveat>").is_empty());
        assert!(user_blocks("<system-reminder>be brief</system-reminder>").is_empty());
        assert!(user_blocks("<task-notification><status>completed</status></task-notification>").is_empty());
    }
    /// The blocks of one `system` record of the subtype `local_command`, as newer Claude Code writes `/rename` and its output.
    fn local_command(content: &str) -> Vec<(Role, String)> {
        let line = serde_json::json!({"type": "system", "subtype": "local_command", "content": content, "level": "info", "isMeta": false}).to_string();
        sample(&[line.as_str()], 10).blocks.iter().map(|b| (b.role, b.text.clone())).collect()
    }
    #[test] fn a_local_command_record_is_the_users_command_with_its_arguments() {
        assert_eq!(local_command("<command-name>/rename</command-name>\n            <command-message>rename</command-message>\n            <command-args>e3-renamed</command-args>"),
            [(Role::User, "/rename e3-renamed".to_owned())]);
        assert_eq!(local_command("<command-name>/exit</command-name>\n            <command-message>exit</command-message>\n            <command-args></command-args>"),
            [(Role::User, "/exit".to_owned())]);
    }
    #[test] fn the_output_of_a_local_command_record_is_output_without_tags() {
        assert_eq!(local_command("<local-command-stdout>Session renamed to: e3-renamed</local-command-stdout>"), [(Role::Output, "Session renamed to: e3-renamed".to_owned())]);
        assert_eq!(local_command("<local-command-stderr>no such file</local-command-stderr>"), [(Role::Output, "no such file".to_owned())]);
    }
    /// A `system` record that is not a local command is a note even when it starts with a service tag: no raw tags
    /// as a "You" turn.
    #[test] fn a_system_record_with_a_reminder_is_a_note_not_the_users_turn() {
        let line = serde_json::json!({"type": "system", "content": "<system-reminder>be brief</system-reminder>", "level": "info"}).to_string();
        let blocks: Vec<_> = sample(&[line.as_str()], 10).blocks.iter().map(|b| (b.role, b.text.clone())).collect();
        assert_eq!(blocks, [(Role::System, "<system-reminder>be brief</system-reminder>".to_owned())]);
    }
    /// A long output of a local command is cut as a shell line's and a tool's result are.
    #[test] fn a_long_local_command_output_is_cut_as_any_programs_output() {
        let long = "x".repeat(2500);
        let shell = serde_json::json!({"type": "user", "message": {"content": format!("<bash-stdout>{long}</bash-stdout><bash-stderr></bash-stderr>")}}).to_string();
        let shell: Vec<_> = sample(&[shell.as_str()], 10).blocks.iter().map(|b| (b.role, b.text.clone())).collect();
        let command = local_command(&format!("<local-command-stdout>{long}</local-command-stdout>"));
        let cut = format!("{}… (500 more chars)", "x".repeat(2000));
        assert_eq!(command, [(Role::Output, cut.clone())]);
        assert_eq!(shell, [(Role::Output, cut)]);
    }
    #[test] fn a_local_command_records_caveat_and_empty_output_are_not_shown() {
        assert!(local_command("<local-command-caveat>Caveat: the messages below were generated by the user</local-command-caveat>").is_empty());
        assert!(local_command("<local-command-stdout></local-command-stdout>").is_empty());
        assert!(local_command("<command-name></command-name><command-args></command-args>").is_empty());
        let empty = serde_json::json!({"type": "system", "subtype": "turn_duration", "durationMs": 1200}).to_string();
        assert!(sample(&[empty.as_str()], 10).blocks.is_empty(), "a record without content");
    }
    #[test] fn a_system_note_that_is_not_a_command_stays_a_note() {
        assert_eq!(local_command("Conversation compacted"), [(Role::System, "Conversation compacted".to_owned())]);
    }
    #[test] fn a_reminder_before_a_request_leaves_the_request() { assert_eq!(user_blocks("<system-reminder>be brief</system-reminder>build the list"), ["build the list"]); }
    #[test] fn text_with_angle_brackets_stays_as_it_was() {
        assert_eq!(user_blocks("use Vec<String> and <b>bold</b>"), ["use Vec<String> and <b>bold</b>"]);
    }
    /// The kinds a chat filter tells apart: the thinking's text is its own kind; a user record Claude Code wrote itself
    /// (`isMeta`) is a note, and the summary of a compaction is a summary — neither is the user's turn.
    #[test] fn thinking_meta_and_compaction_summary_are_their_own_kinds() {
        let lines = [
            serde_json::json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "let me see"}, {"type": "thinking", "thinking": "", "signature": "x"}, {"type": "text", "text": "done"}]}}).to_string(),
            serde_json::json!({"type": "user", "isMeta": true, "message": {"content": "Base directory for this skill: /x"}}).to_string(),
            serde_json::json!({"type": "user", "isCompactSummary": true, "message": {"content": "This session is being continued from a previous conversation /tmp/old.jsonl"}}).to_string(),
            serde_json::json!({"type": "user", "message": {"content": "my own words"}}).to_string(),
        ];
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let t = sample(&lines, 10);
        let got: Vec<(Role, &str)> = t.blocks.iter().map(|b| (b.role, b.text.as_str())).collect();
        assert_eq!(got, [(Role::Thinking, "let me see"), (Role::Assistant, "done"), (Role::System, "Base directory for this skill: /x"),
            (Role::Summary, "This session is being continued from a previous conversation /tmp/old.jsonl"), (Role::User, "my own words")]);
        assert_eq!(t.previous, Some(PathBuf::from("/tmp/old.jsonl")), "a compaction's summary still names the file it continues");
    }
    /// The follow's reading gives what the whole reading gives, read in pieces cut anywhere.
    #[test] fn the_tail_in_pieces_reads_what_the_whole_read_reads() {
        let dir = crate::test_dir::TestDir::new("transcript", "tail");
        let path = dir.join("t.jsonl");
        let all = [r#"{"type":"user","message":{"content":"one"}}"#, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"two"},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}"#, r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"out"}]}}"#].join("\n") + "\n";
        let mut tail = Tail::new(path.clone(), usize::MAX);
        let mut got = Vec::new();
        for cut in [0, 7, 30, 31, 90, all.len()] {
            std::fs::write(&path, &all[..cut]).unwrap();
            match tail.more().unwrap() { More::Anew(t) => got.extend(t.blocks), More::Added(b) => got.extend(b) }
        }
        let whole = read(&path, usize::MAX).unwrap().blocks;
        let pairs = |b: &[Block]| b.iter().map(|b| (b.role, b.text.clone())).collect::<Vec<_>>();
        assert_eq!(pairs(&got), pairs(&whole));
        assert_eq!(whole.len(), 4);
    }
    #[test] fn continuation() { let t=sample(&[r#"{"type":"user","message":{"content":"This session is being continued from a previous conversation /tmp/old.jsonl"}}"#],10); assert_eq!(t.previous,Some(PathBuf::from("/tmp/old.jsonl"))); }
    #[test] fn summary() { let t=sample(&[r#"{"type":"summary","summary":"brief"}"#],10); assert_eq!(t.blocks[0].role,Role::Summary); }
    #[test] fn nul_bytes_replaced() { let t=sample(&["{\"type\":\"user\",\"message\":{\"content\":\"a\\u0000b\"}}"],10); assert!(!t.blocks[0].text.contains('\0')); assert_eq!(t.blocks[0].text,"a\u{2400}b"); }
    #[test] fn invalid() { let t=sample(&["oops",r#"{"type":"user","message":{"content":"yes"}}"#],10); assert_eq!(t.total_lines,2); assert_eq!(t.blocks.len(),1); }
    #[test] fn limit() { let t=sample(&[r#"{"type":"user","message":{"content":"one"}}"#,r#"{"type":"user","message":{"content":"two"}}"#],1); assert!(t.truncated); assert_eq!(t.total_lines,2); }
}
