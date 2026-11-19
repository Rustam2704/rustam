use crate::state_words;
use rustam_client::{blocking, units};
use std::time::Duration;

/// Asks every session at once, one thread each, so that sessions that do not answer cost one wait in all
/// and not one wait each. The answers are in the order of `ids`.
fn observe_all<T: Send>(ids: &[&str], observe: impl Fn(&str) -> T + Sync) -> Vec<T> {
    std::thread::scope(|scope| {
        let asks: Vec<_> = ids.iter().map(|id| scope.spawn(|| observe(id))).collect();
        asks.into_iter().map(|ask| ask.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    })
}

pub fn list_sessions(json: bool) -> Result<i32, String> {
    let mut rows = Vec::new();
    let units = units::list_sessions()?;
    let ids: Vec<&str> = units.iter().map(|unit| unit.id.as_str()).collect();
    let welcomes = observe_all(&ids, |id| blocking::observe_once(id, Duration::from_secs(1)));
    for (unit, welcome) in units.iter().zip(welcomes) {
        let id = &unit.id;
        let mut row = serde_json::json!({
            "id": id, "name": unit.description, "state": "не отвечает", "program": null, "pid": null,
            "cwd": null, "agents": 0, "tasks": 0, "status": null
        });
        match welcome {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};

    #[test]
    fn sessions_are_asked_at_once_and_answers_keep_their_order() {
        // Every ask waits until all asks have begun: one after another, the first would give up alone.
        let ids = ["a", "b", "c", "d"];
        let begun = (Mutex::new(0), Condvar::new());
        let answers = observe_all(&ids, |id| {
            let mut count = begun.0.lock().unwrap();
            *count += 1;
            begun.1.notify_all();
            let (count, _) = begun.1.wait_timeout_while(count, Duration::from_secs(2), |n| *n < ids.len()).unwrap();
            (id.to_owned(), *count == ids.len())
        });
        assert_eq!(answers, ids.iter().map(|id| (id.to_string(), true)).collect::<Vec<_>>());
    }
}
