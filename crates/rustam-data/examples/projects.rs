use rustam_data::store::{self, Store};
use serde_json::{Value, json};
use std::path::PathBuf;

fn main() {
    let mut json_output = false;
    let mut agents_json: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json_output = true,
            "--agents-json" => agents_json = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            _ => usage(),
        }
    }
    let mut store = Store::load(&rustam_data::load::Places::from_env());
    store.refresh_live();
    if let Some(path) = agents_json {
        let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        store.bg = store::parse_agents_json(&bytes).expect("agents JSON must be a complete array");
    }
    let projects: Vec<Value> = store.projects().iter().map(|project| {
        let mut sessions: Vec<Value> = project.sessions.iter().map(|session| {
            let running = store.live.iter().find(|item| item.session_id == session.id);
            let background = store.bg.iter().find(|item| item.session_id.as_deref() == Some(session.id.as_str()));
            let alive = running.is_some() || background.is_some_and(|item| item.alive());
            let status = running.map_or(if background.is_some_and(|item| item.alive()) { "busy" } else { "idle" }, |item| if item.status == "busy" { "busy" } else { "idle" });
            json!({
                "name": store.session_name(&session.id).unwrap_or(&session.title),
                "id": session.id,
                "alive": alive,
                "status": status,
                "background": background.is_some()
            })
        }).collect();
        for bg in store.bg.iter().filter(|item| item.cwd == project.path && !project.sessions.iter().any(|s| item.session_id.as_deref() == Some(s.id.as_str()))) {
            sessions.push(json!({
                "name": bg.id,
                "id": bg.session_id.as_deref().unwrap_or(&bg.id),
                "alive": bg.alive(),
                "status": if bg.alive() { "busy" } else { "idle" },
                "background": true
            }));
        }
        json!({
            "name": project.title.as_deref().unwrap_or(&project.name),
            "path": project.path,
            "pinned": project.pinned,
            "session_count": sessions.len(),
            "sessions": sessions
        })
    }).collect();
    if json_output {
        println!("{}", serde_json::to_string_pretty(&projects).expect("serialize projects"));
    } else {
        for project in &projects {
            println!("{} | {} | pinned={} | sessions={}", project["name"].as_str().unwrap_or(""), project["path"].as_str().unwrap_or(""), project["pinned"], project["session_count"]);
            for session in project["sessions"].as_array().into_iter().flatten() {
                println!("  {} | {} | alive={} | {}{}", session["name"].as_str().unwrap_or(""), session["id"].as_str().unwrap_or(""), session["alive"], session["status"].as_str().unwrap_or("idle"), if session["background"] == true { " | background" } else { "" });
            }
        }
    }
}

fn usage() -> ! {
    eprintln!("Usage: projects [--json] [--agents-json FILE]");
    std::process::exit(2);
}
