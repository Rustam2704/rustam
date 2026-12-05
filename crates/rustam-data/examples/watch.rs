use std::{cell::{Cell, RefCell}, collections::HashMap, env, error::Error, rc::Rc, time::Duration};

use calloop::{timer::{TimeoutAction, Timer}, EventLoop};
use rustam_data::{load::{load, Paths}, store::{self, LiveSession}, watch::{Event, Watch}};

fn stamp() -> String { chrono::Local::now().format("%H:%M:%S").to_string() }

fn describe_changes(old: &[LiveSession], fresh: &[LiveSession]) {
    let previous: HashMap<_, _> = old.iter().map(|s| (s.pid, (s.name.as_deref(), s.status.as_str()))).collect();
    let current: HashMap<_, _> = fresh.iter().map(|s| (s.pid, (s.name.as_deref(), s.status.as_str()))).collect();
    for s in fresh {
        if previous.get(&s.pid) != current.get(&s.pid) {
            println!("{} Records pid={} name={} status={}", stamp(), s.pid, s.name.as_deref().unwrap_or(""), s.status);
        }
    }
    for s in old {
        if !current.contains_key(&s.pid) {
            println!("{} Records pid={} name={} status=gone", stamp(), s.pid, s.name.as_deref().unwrap_or(""));
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let mut exit_after = None;
    while let Some(arg) = args.next() {
        if arg == "--exit-after" {
            exit_after = Some(args.next().ok_or("--exit-after needs seconds")?.parse::<u64>()?);
        } else { return Err(format!("unknown argument: {arg}").into()); }
    }
    let paths = Paths::from_env();
    let loaded = load(&paths, false);
    if let Some(error) = &loaded.registry_unreadable { eprintln!("registry unreadable: {error}"); }
    println!("{} projects={} live={}", stamp(), loaded.projects.len(), loaded.live.len());
    let mut event_loop = EventLoop::<()>::try_new()?;
    let handle = event_loop.handle();
    let pending = Rc::new(RefCell::new(Vec::new()));
    let queue = pending.clone();
    let mut watch = Watch::new(&handle, &paths, move |event| queue.borrow_mut().push(event))?;
    watch.sync(&store::read_live_with_tasks(&rustam_data::load::Places { paths: paths.clone(), ..rustam_data::load::Places::from_env() }, &paths.claude.join("sessions")));
    let mut live = loaded.live;
    let done = Rc::new(Cell::new(false));
    if let Some(seconds) = exit_after {
        let done_timer = done.clone();
        handle.insert_source(Timer::from_duration(Duration::from_secs(seconds)), move |_, _, _| {
            done_timer.set(true);
            TimeoutAction::Drop
        })?;
    }
    while !done.get() {
        event_loop.dispatch(None, &mut ())?;
        let events = std::mem::take(&mut *pending.borrow_mut());
        for event in events {
            match event {
                Event::Records | Event::Gone(_) => {
                    let fresh = store::read_live(&paths.claude.join("sessions"));
                    if let Event::Gone(pid) = event { println!("{} Gone pid={pid}", stamp()); }
                    else { println!("{} Records", stamp()); }
                    describe_changes(&live, &fresh);
                    watch.sync(&store::read_live_with_tasks(&rustam_data::load::Places { paths: paths.clone(), ..rustam_data::load::Places::from_env() }, &paths.claude.join("sessions")));
                    live = fresh;
                }
                Event::Registry => println!("{} Registry", stamp()),
                Event::Transcript => println!("{} Transcript", stamp()),
                Event::BgChanged => println!("{} BgChanged", stamp()),
                Event::Bg(sessions) => {
                    println!("{} Bg count={}", stamp(), sessions.len());
                    for s in sessions { println!("{} Bg id={} name={} status={}", stamp(), s.id, s.name.as_deref().unwrap_or(""), s.status); }
                }
                Event::Tasks(path) => println!("{} Tasks {}", stamp(), path.display()),
            }
        }
    }
    Ok(())
}
