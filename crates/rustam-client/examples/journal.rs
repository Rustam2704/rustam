//! Prints what the journal knows about rustam sessions.
//! No arguments: sessions that started in the last 24 hours, one line each.
//! With `<id>`: the whole record of that session.
use rustam_client::journal::{SessionRecord, read_session, scan_since};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn when(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let ago = SystemTime::now()
        .duration_since(t)
        .map_or(0, |d| d.as_secs());
    format!("{secs} ({ago}s ago)")
}

fn line(s: &SessionRecord) -> String {
    format!(
        "{} name={} program={} cwd={} state={} end={} started={}",
        s.id,
        s.launch_name.as_deref().unwrap_or("-"),
        s.program.as_deref().unwrap_or("-"),
        s.cwd.as_deref().unwrap_or("-"),
        s.state
            .as_ref()
            .map_or_else(|| "-".to_string(), |v| format!("{v:?}")),
        s.ended
            .as_ref()
            .map_or_else(|| "-".to_string(), |(_, r)| r.clone()),
        s.started.map_or_else(|| "-".to_string(), when),
    )
}

fn main() {
    match std::env::args().nth(1) {
        None => {
            let since = SystemTime::now() - Duration::from_secs(24 * 3600);
            match scan_since(since) {
                Ok((sessions, count)) => {
                    for s in &sessions {
                        println!("{}", line(s));
                    }
                    eprintln!("{} sessions from {count} journal entries", sessions.len());
                }
                Err(e) => {
                    eprintln!("journal: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(id) => match read_session(&id) {
            Ok(Some(s)) => println!("{s:#?}"),
            Ok(None) => println!("no records for {id}"),
            Err(e) => {
                eprintln!("journal: {e}");
                std::process::exit(1);
            }
        },
    }
}
