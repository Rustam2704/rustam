use crate::state_words;
use rustam_client::{blocking, units};
use std::time::Duration;

pub fn list_sessions(json: bool) -> Result<i32, String> {
    let mut rows = Vec::new();
    for unit in units::list_sessions()? {
        let id = &unit.id;
        let mut row = serde_json::json!({
            "id": id, "name": unit.description, "state": "не отвечает", "program": null, "pid": null,
            "cwd": null, "agents": 0, "tasks": 0, "status": null
        });
        match blocking::observe_once(id, Duration::from_secs(1)) {
            Ok(welcome) if welcome.proto > rustam_proto::PROTO => row["state"] = "запущена более новой версией".into(),
            Ok(welcome) => {
                row["state"] = welcome.state.as_ref().map(state_words).unwrap_or_else(|| "работает".into()).into();
                row["program"] = serde_json::json!(welcome.program_name);
                row["pid"] = serde_json::json!(welcome.program_pid);
                row["cwd"] = serde_json::json!(welcome.cwd);
                row["agents"] = serde_json::json!(welcome.agents.by_id.len());
                row["tasks"] = serde_json::json!(welcome.agents.tasks.len());
                row["status"] = serde_json::json!(welcome.stream_status);
            }
            Err(_) => {}
        }
        rows.push(row);
    }
    if json { println!("{}", serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?); }
    else { for row in rows {
        println!("{}\t{}\t{}\t{}\t{}\t{}\tагенты: {}\tзадачи: {}\t{}",
            row["id"].as_str().unwrap_or(""), row["name"].as_str().unwrap_or(""),
            row["state"].as_str().unwrap_or(""), row["program"].as_str().unwrap_or("—"),
            row["pid"].as_u64().map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
            row["cwd"].as_str().unwrap_or("—"), row["agents"], row["tasks"],
            row["status"].as_str().map(str::to_owned).unwrap_or_else(|| if row["status"].is_null() { "".into() } else { row["status"].to_string() }));
    } }
    Ok(0)
}
