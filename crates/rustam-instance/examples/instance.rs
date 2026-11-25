use std::time::{Duration, Instant};

use calloop::EventLoop;
use rustam_instance::{Claim, Request, claim, parse_cli};

fn main() -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut exit_after = None;
    let mut forwarded = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--exit-after" {
            let seconds = args.next().ok_or("--exit-after requires seconds")?
                .parse::<u64>().map_err(|e| e.to_string())?;
            exit_after = Some(Duration::from_secs(seconds));
        } else {
            forwarded.push(arg);
        }
    }
    let cli = parse_cli(forwarded, &cwd)?;
    if !cli.rest.is_empty() { return Err(format!("unknown arguments: {:?}", cli.rest)); }
    let mut event_loop: EventLoop<'_, ()> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let own = Request {
        commands: cli.commands,
        activation_token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|s| !s.is_empty()),
    };
    let handle = event_loop.handle();
    match claim(&handle, cli.instance.as_deref(), own, |request, _answer| {
        println!("{request:?}");
    }, |_| eprintln!("the bus connection is gone"))? {
        Claim::Forwarded => println!("forwarded"),
        Claim::First(_instance) => {
            let deadline = exit_after.map(|duration| Instant::now() + duration);
            loop {
                let timeout = deadline.map(|end| end.saturating_duration_since(Instant::now()));
                if timeout == Some(Duration::ZERO) { break; }
                event_loop.dispatch(timeout, &mut ()).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}
