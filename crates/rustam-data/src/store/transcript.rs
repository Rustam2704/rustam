use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{fs::File, io::{self, BufRead, BufReader}, path::{Path, PathBuf}};

/// `Output`: what Claude Code writes in the user's place as the output of a shell line (`!`) or of a slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role { User, Assistant, Tool, ToolResult, System, Summary, Output }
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
/// `read` of records that are not in a file (the sample conversation of `--sample` is made of them).
pub fn read_from(mut reader: impl BufRead, max_blocks: usize) -> io::Result<Transcript> {
    let mut result = Transcript { blocks: Vec::new(), previous: None, truncated: false, total_lines: 0 };
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        result.total_lines += 1;
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { line.clear(); continue; };
        line.clear();
        let time = v.get("timestamp").and_then(Value::as_str).and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|t| t.with_timezone(&Utc));
        let mut push = |role, text: String| {
            if text.trim().is_empty() { return; }
            // interior NUL bytes (tool output sometimes carries them) are shown as the visible symbol U+2400, since text widgets cannot take them
            let text = if text.contains('\0') { text.replace('\0', "\u{2400}") } else { text };
            if result.blocks.len() < max_blocks { result.blocks.push(Block { role, time, text }); }
            else { result.truncated = true; }
        };
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                let content = v.pointer("/message/content");
                if let Some(s) = content.and_then(Value::as_str) {
                    let text = strip_reminders(s);
                    if result.previous.is_none() { result.previous = previous_path(&text); }
                    if let Some((role, text)) = user_text(&text) { push(role, text); }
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
                    let text = strip_reminders(&user);
                    if result.previous.is_none() { result.previous = previous_path(&text); }
                    if let Some((role, text)) = user_text(&text) { push(role, text); }
                    for text in results { push(Role::ToolResult, text); }
                }
            }
            Some("assistant") => {
                if let Some(items) = v.pointer("/message/content").and_then(Value::as_array) {
                    for item in items {
                        match item.get("type").and_then(Value::as_str) {
                            Some("text") => push(Role::Assistant, item.get("text").and_then(Value::as_str).unwrap_or("").to_owned()),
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
    // A program's output — a tool's result, a shell line's or a local command's (`Output`) — is cut by one rule.
    for b in &mut result.blocks {
        if matches!(b.role, Role::ToolResult | Role::Output) && b.text.chars().count() > 2000 {
            let more = b.text.chars().count() - 2000;
            b.text = format!("{}… ({more} more chars)", b.text.chars().take(2000).collect::<String>());
        }
    }
    Ok(result)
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
    #[test] fn continuation() { let t=sample(&[r#"{"type":"user","message":{"content":"This session is being continued from a previous conversation /tmp/old.jsonl"}}"#],10); assert_eq!(t.previous,Some(PathBuf::from("/tmp/old.jsonl"))); }
    #[test] fn summary() { let t=sample(&[r#"{"type":"summary","summary":"brief"}"#],10); assert_eq!(t.blocks[0].role,Role::Summary); }
    #[test] fn nul_bytes_replaced() { let t=sample(&["{\"type\":\"user\",\"message\":{\"content\":\"a\\u0000b\"}}"],10); assert!(!t.blocks[0].text.contains('\0')); assert_eq!(t.blocks[0].text,"a\u{2400}b"); }
    #[test] fn invalid() { let t=sample(&["oops",r#"{"type":"user","message":{"content":"yes"}}"#],10); assert_eq!(t.total_lines,2); assert_eq!(t.blocks.len(),1); }
    #[test] fn limit() { let t=sample(&[r#"{"type":"user","message":{"content":"one"}}"#,r#"{"type":"user","message":{"content":"two"}}"#],1); assert!(t.truncated); assert_eq!(t.total_lines,2); }
}
