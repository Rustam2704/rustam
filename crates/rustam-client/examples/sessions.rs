use calloop::{timer::{Timer, TimeoutAction}, EventLoop};
use rustam_client::{launch::{self, SessionRequest}, sessions::Sessions};
use std::{cell::Cell, env, rc::Rc, time::{Duration, SystemTime, UNIX_EPOCH}};

fn main() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut exit_after = None;
    let mut start = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--exit-after" => { exit_after = Some(args.get(i + 1).ok_or("--exit-after needs seconds")?.parse::<u64>().map_err(|e| e.to_string())?); i += 2; }
            "--start" if args.get(i + 1).map(String::as_str) == Some("--") => { start = Some(args[i + 2..].to_vec()); break; }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let mut loop_ = EventLoop::<()>::try_new().map_err(|e| e.to_string())?;
    let handle = loop_.handle();
    let _sessions = Sessions::new(&handle, |event| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        println!("{}.{:03} {event:?}", now.as_secs(), now.subsec_millis());
    })?;
    if let Some(program) = start {
        if program.is_empty() { return Err("--start -- needs a program".into()); }
        let project_dir = env::current_dir().map_err(|e| e.to_string())?;
        let launch_name = project_dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // a run outside the window, like `rustam-ctl run`: the file name decides
        let claude = launch::is_claude(&program[0]);
        let pending = launch::start_session_nowait(SessionRequest { program, project_dir, launch_name,
            cols: 138, rows: 53, cell_w: 10, cell_h: 20, colors: Default::default(), plugin_dirs: Vec::new(), resume: None, fork: false, rename: false, prompt: None, fullscreen: false, claude, memory: rustam_proto::unit::MemoryLimits::from_meminfo() })
            .map_err(|e| e.to_string())?;
        println!("start id={} job={}", pending.id, pending.job);
    }
    let done = Rc::new(Cell::new(false));
    if let Some(seconds) = exit_after {
        let done_event = done.clone();
        handle.insert_source(Timer::from_duration(Duration::from_secs(seconds)), move |_, _, _| {
            done_event.set(true); TimeoutAction::Drop
        }).map_err(|e| e.to_string())?;
    }
    while !done.get() { loop_.dispatch(None, &mut ()).map_err(|e| e.to_string())?; }
    Ok(())
}
