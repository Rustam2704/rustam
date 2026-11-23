use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{fs::File, io::{self, BufRead, BufReader}, path::{Path, PathBuf}};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role { User, Assistant, Tool, ToolResult, System, Summary }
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
pub fn read(path: &Path, max_blocks: usize) -> io::Result<Transcript> {
    let mut result = Transcript { blocks: Vec::new(), previous: None, truncated: false, total_lines: 0 };
    let mut reader = BufReader::new(File::open(path)?);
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
                    push(Role::User, text);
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
                    push(Role::User, text);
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
            Some("system") => push(Role::System, v.get("content").and_then(Value::as_str).unwrap_or("").chars().take(300).collect()),
            _ => {}
        }
    }
    for b in &mut result.blocks {
        if b.role == Role::ToolResult && b.text.chars().count() > 2000 {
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
    #[test] fn continuation() { let t=sample(&[r#"{"type":"user","message":{"content":"This session is being continued from a previous conversation /tmp/old.jsonl"}}"#],10); assert_eq!(t.previous,Some(PathBuf::from("/tmp/old.jsonl"))); }
    #[test] fn summary() { let t=sample(&[r#"{"type":"summary","summary":"brief"}"#],10); assert_eq!(t.blocks[0].role,Role::Summary); }
    #[test] fn nul_bytes_replaced() { let t=sample(&["{\"type\":\"user\",\"message\":{\"content\":\"a\\u0000b\"}}"],10); assert!(!t.blocks[0].text.contains('\0')); assert_eq!(t.blocks[0].text,"a\u{2400}b"); }
    #[test] fn invalid() { let t=sample(&["oops",r#"{"type":"user","message":{"content":"yes"}}"#],10); assert_eq!(t.total_lines,2); assert_eq!(t.blocks.len(),1); }
    #[test] fn limit() { let t=sample(&[r#"{"type":"user","message":{"content":"one"}}"#,r#"{"type":"user","message":{"content":"two"}}"#],1); assert!(t.truncated); assert_eq!(t.total_lines,2); }
}
