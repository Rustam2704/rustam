//! The set of Claude Code agents and background tasks, driven by the plugin's hook events.
//!
//! One pure function: `apply(set, event) -> changed`. The set itself and its operations live in
//! `rustam_proto::Agents`; this module only decides which event does which operation.

use rustam_proto::{Agent, Agents, BackgroundTask, HookEvent};
use serde_json::Value;
use std::collections::BTreeMap;

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The Claude Code session id of a `SessionStart` event.
pub fn session_id(event: &HookEvent) -> Option<&str> {
    if event.name == "SessionStart" { text(&event.payload, "session_id") } else { None }
}

/// Rebuilds the set from the `background_tasks` list that `Stop` and `SubagentStop` carry. The list is
/// the source of truth for background work. Foreground agents are never in it: they stay while the turn
/// goes on (`keep_foreground`) and are dropped when the turn is over.
fn replace_from_list(agents: &mut Agents, list: &[Value], keep_foreground: bool) {
    let mut by_id = BTreeMap::new();
    let mut tasks = Vec::new();
    for entry in list {
        let Some(id) = text(entry, "id") else { continue };
        match text(entry, "type") {
            Some("subagent") => {
                by_id.insert(id.to_owned(), Agent { background: true });
            }
            // Every other kind of work in flight is a task of its kind: Claude Code names `shell`, `monitor`,
            // `workflow`, and the raw kind of one it has no label for.
            Some(kind) => tasks.push(BackgroundTask { id: id.to_owned(), kind: kind.to_owned() }),
            None => {}
        }
    }
    if keep_foreground {
        for (id, agent) in &agents.by_id {
            if !agent.background {
                by_id.entry(id.clone()).or_insert_with(|| agent.clone());
            }
        }
    }
    agents.replace(by_id, tasks);
}

/// Applies one hook event to the set; true when the set is different afterwards.
pub fn apply(agents: &mut Agents, event: &HookEvent) -> bool {
    let before = agents.clone();
    let payload = &event.payload;
    match event.name.as_str() {
        "SubagentStart" => {
            if let Some(id) = text(payload, "agent_id")
                && !agents.by_id.contains_key(id)
            {
                agents.start(id);
            }
        }
        "SubagentStop" => {
            let id = text(payload, "agent_id");
            if let Some(id) = id {
                agents.end(id);
            }
            if let Some(list) = payload.get("background_tasks").and_then(Value::as_array) {
                replace_from_list(agents, list, true);
                // The agent that just stopped is over, whatever the list still says about it.
                if let Some(id) = id {
                    agents.end(id);
                }
            }
        }
        "Stop" => {
            if let Some(list) = payload.get("background_tasks").and_then(Value::as_array) {
                replace_from_list(agents, list, false);
            }
        }
        "UserPromptSubmit" => agents.turn_interrupted(),
        "PostToolUse" if text(payload, "tool_name") == Some("Agent") => {
            let response = payload.get("tool_response").unwrap_or(&Value::Null);
            if let Some(id) = text(response, "agentId") {
                match text(response, "status") {
                    Some("async_launched") => {
                        if !agents.by_id.contains_key(id) {
                            agents.start(id);
                        }
                        agents.mark_background(id);
                    }
                    Some("completed") => agents.end(id),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    *agents != before
}

/// A turn ended or was interrupted: agents that are not background are gone.
pub fn turn_ended(agents: &mut Agents) -> bool {
    let before = agents.clone();
    agents.turn_interrupted();
    *agents != before
}

/// The program ended: nothing it started is tracked any more.
pub fn program_ended(agents: &mut Agents) -> bool {
    let before = agents.clone();
    agents.clear();
    *agents != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(name: &str, payload: Value) -> HookEvent {
        HookEvent { name: name.into(), payload }
    }
    fn ids(agents: &Agents) -> Vec<&str> {
        agents.by_id.keys().map(String::as_str).collect()
    }
    fn launched(id: &str) -> HookEvent {
        event(
            "PostToolUse",
            json!({"session_id": "s1", "tool_name": "Agent",
                   "tool_response": {"status": "async_launched", "agentId": id, "isAsync": true}}),
        )
    }

    #[test]
    fn background_agent_from_launch_to_stop() {
        let mut a = Agents::default();
        assert!(apply(&mut a, &launched("a1")));
        assert!(a.by_id["a1"].background);
        // SubagentStart after the launch must not drop the background mark.
        assert!(!apply(&mut a, &event("SubagentStart", json!({"session_id": "s1", "agent_id": "a1", "agent_type": "general-purpose"}))));
        assert!(a.by_id["a1"].background);
        let stop = event("SubagentStop", json!({"session_id": "s1", "agent_id": "a1", "background_tasks": []}));
        assert!(apply(&mut a, &stop));
        assert_eq!(a, Agents::default());
    }

    #[test]
    fn start_before_launch_still_background() {
        let mut a = Agents::default();
        assert!(apply(&mut a, &event("SubagentStart", json!({"session_id": "s1", "agent_id": "a1", "agent_type": "x"}))));
        assert!(!a.by_id["a1"].background);
        assert!(apply(&mut a, &launched("a1")));
        assert!(a.by_id["a1"].background);
    }

    #[test]
    fn completed_tool_response_ends_agent() {
        let mut a = Agents::default();
        a.start("a1");
        let done = event("PostToolUse", json!({"tool_name": "Agent", "tool_response": {"status": "completed", "agentId": "a1", "isAsync": false}}));
        assert!(apply(&mut a, &done));
        assert!(a.by_id.is_empty());
        // Other tools and unknown statuses leave the set alone.
        let other = event("PostToolUse", json!({"tool_name": "Bash", "tool_response": {"status": "completed", "agentId": "a1"}}));
        assert!(!apply(&mut a, &other));
    }

    #[test]
    fn stop_with_agent_and_command() {
        let mut a = Agents::default();
        a.start("fg");
        let stop = event(
            "Stop",
            json!({"session_id": "s1", "background_tasks": [
                {"id": "a9", "type": "subagent", "status": "running", "description": "d", "agent_type": "general-purpose"},
                {"id": "b3", "type": "shell", "status": "running", "description": "sleep", "command": "sleep 100"}]}),
        );
        assert!(apply(&mut a, &stop));
        // The foreground agent is not in the list and the turn is over: it is gone.
        assert_eq!(ids(&a), ["a9"]);
        assert!(a.by_id["a9"].background);
        assert_eq!(a.tasks, [BackgroundTask { id: "b3".into(), kind: "shell".into() }]);
        // The same list again changes nothing.
        assert!(!apply(&mut a, &stop));
    }

    #[test]
    fn a_monitor_and_a_workflow_are_background_tasks_too() {
        let mut a = Agents::default();
        let stop = event("Stop", json!({"background_tasks": [
            {"id": "m1", "type": "monitor", "status": "running", "description": "watch the log"},
            {"id": "w1", "type": "workflow", "status": "running", "description": "d", "name": "build"},
            {"id": "x", "status": "running", "description": "no type"}]}));
        assert!(apply(&mut a, &stop));
        let kinds: Vec<_> = a.tasks.iter().map(|t| (t.id.as_str(), t.kind.as_str())).collect();
        assert_eq!(kinds, [("m1", "monitor"), ("w1", "workflow")]);
    }

    #[test]
    fn stop_with_empty_list_clears_background() {
        let mut a = Agents::default();
        apply(&mut a, &launched("a1"));
        a.tasks.push(BackgroundTask { id: "b1".into(), kind: "shell".into() });
        assert!(apply(&mut a, &event("Stop", json!({"session_id": "s1", "background_tasks": []}))));
        assert_eq!(a, Agents::default());
    }

    #[test]
    fn event_without_the_field_leaves_the_set() {
        let mut a = Agents::default();
        apply(&mut a, &launched("a1"));
        a.start("fg");
        let before = a.clone();
        // No `background_tasks` field: the foreground agent survives even a `Stop`.
        assert!(!apply(&mut a, &event("Stop", json!({"session_id": "s1"}))));
        // The end of an unknown agent without the field: nothing at all.
        assert!(!apply(&mut a, &event("SubagentStop", json!({"session_id": "s1", "agent_id": "ghost"}))));
        for name in ["SessionStart", "SessionEnd", "Whatever"] {
            assert!(!apply(&mut a, &event(name, json!({"session_id": "s2", "source": "clear", "reason": "clear"}))));
        }
        assert_eq!(a, before);
    }

    #[test]
    fn unknown_agent_stop_changes_nothing() {
        let mut a = Agents::default();
        apply(&mut a, &launched("a1"));
        let before = a.clone();
        let stop = event("SubagentStop", json!({"session_id": "s1", "agent_id": "internal", "background_tasks": [
            {"id": "a1", "type": "subagent", "status": "running", "description": "d", "agent_type": "x"}]}));
        assert!(!apply(&mut a, &stop));
        assert_eq!(a, before);
    }

    #[test]
    fn subagent_stop_keeps_foreground_but_stop_drops_it() {
        let mut a = Agents::default();
        a.start("fg");
        a.start("other");
        let stop = event("SubagentStop", json!({"agent_id": "other", "background_tasks": []}));
        assert!(apply(&mut a, &stop));
        assert_eq!(ids(&a), ["fg"]);
        assert!(apply(&mut a, &event("Stop", json!({"background_tasks": []}))));
        assert!(a.by_id.is_empty());
    }

    #[test]
    fn interrupt_removes_only_foreground() {
        let mut a = Agents::default();
        apply(&mut a, &launched("bg"));
        a.start("fg");
        assert!(turn_ended(&mut a));
        assert_eq!(ids(&a), ["bg"]);
        assert!(!turn_ended(&mut a));
        a.start("fg2");
        assert!(apply(&mut a, &event("UserPromptSubmit", json!({"session_id": "s1", "prompt": "hi"}))));
        assert_eq!(ids(&a), ["bg"]);
    }

    #[test]
    fn clear_keeps_agents_and_remembers_the_new_session() {
        let mut a = Agents::default();
        apply(&mut a, &launched("bg"));
        let before = a.clone();
        let end = event("SessionEnd", json!({"session_id": "old", "reason": "clear"}));
        let start = event("SessionStart", json!({"session_id": "new", "source": "clear"}));
        assert!(!apply(&mut a, &end));
        assert!(!apply(&mut a, &start));
        assert_eq!(a, before);
        assert_eq!(session_id(&start), Some("new"));
        assert_eq!(session_id(&end), None);
        // The old agent's later events carry the new session id; only agent_id counts.
        let stop = event("SubagentStop", json!({"session_id": "new", "agent_id": "bg", "background_tasks": []}));
        assert!(apply(&mut a, &stop));
        assert!(a.by_id.is_empty());
    }

    #[test]
    fn program_end_resets() {
        let mut a = Agents::default();
        apply(&mut a, &launched("bg"));
        a.tasks.push(BackgroundTask { id: "b1".into(), kind: "shell".into() });
        assert!(program_ended(&mut a));
        assert_eq!(a, Agents::default());
        assert!(!program_ended(&mut a));
    }
}
