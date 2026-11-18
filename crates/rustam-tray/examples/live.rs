//! Live check ON THE SESSION BUS: puts a tray item on the panel and walks it through the states. A click prints a
//! line. Give it an id and a bus name of its own so that it never meets the real hub's item:
//! `cargo run -p rustam-tray --example live -- rustam-tray-trial org.kde.StatusNotifierItem-rustam-tray-trial 6`
use std::{cell::Cell, rc::Rc, time::Duration};

use calloop::{EventLoop, timer::{TimeoutAction, Timer}};
use rustam_tray::{AppState, Tray, TrayConfig};

fn main() {
    let mut args = std::env::args().skip(1);
    let id = args.next().unwrap_or_else(|| "rustam-tray-trial".to_owned());
    let bus_name = args.next();
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(6);
    let mut event_loop = EventLoop::<()>::try_new().expect("event loop");
    let handle = event_loop.handle();
    let mut config = TrayConfig::new(id, "rustam tray trial");
    config.bus_name = bus_name;
    let tray = match Tray::new(&handle, config, |token| println!("activated, token: {token:?}")) {
        Ok(tray) => Rc::new(tray),
        Err(error) => {
            eprintln!("no tray: {error}");
            return;
        }
    };
    let order = [AppState::Working, AppState::Attention, AppState::Done, AppState::Quiet];
    let step = Rc::new(Cell::new(0usize));
    tray.set_state(order[0]);
    let walker = tray.clone();
    handle
        .insert_source(Timer::from_duration(Duration::from_secs(seconds)), move |_, _, _| {
            let next = step.get() + 1;
            step.set(next);
            walker.set_state(order[next % order.len()]);
            println!("state {:?}", order[next % order.len()]);
            TimeoutAction::ToDuration(Duration::from_secs(seconds))
        })
        .expect("timer");
    loop {
        event_loop.dispatch(None, &mut ()).expect("dispatch");
    }
}
