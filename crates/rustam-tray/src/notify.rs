//! Desktop notifications for the hub: a client of `org.freedesktop.Notifications`.
//!
//! A session that asks for permission while the window is not in front gets one notification, keyed by the
//! session id, with a "Show" action. The notification is replaced when the same key shows again and closed by
//! `close` when the request is gone. When the owner presses "Show" (or the body), the notification server sends
//! `ActivationToken(id, token)` and then `ActionInvoked(id, action)`; the pair goes into the event loop as
//! `on_show(key, Some(token))`, so the window can raise itself with the token.
//!
//! One worker thread owns the bus connection and the table `key <-> server id`; callers only send it messages, so
//! no call blocks. The signals of the service arrive on one stream (one thread blocked on it, no timers), in the
//! order the server sent them, and go to the same worker queue as the commands.
use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, Sender},
    path::PathBuf,
};

use crate::tr_key;
use calloop::{
    LoopHandle,
    channel::{self, Event},
};
use zbus::{
    MatchRule,
    blocking::{Connection, MessageIterator, connection::Builder},
    message::Type,
    zvariant::Value,
};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What the worker is told.
enum Msg {
    Show { key: String, summary: String, body: String, action: String },
    Close { key: String },
    Signal(Signal),
    Quit,
}

/// The signals of the service the hub cares about.
enum Signal {
    Token(u32, String),
    Action(u32, String),
    Closed(u32),
}

/// The notifications of the hub on the session bus. Dropping it closes every notification it still has — the worker does
/// it after the notifier is gone, nobody waits for it (a server that does not answer never holds the window's close). What
/// a window could not close (it was killed, it fell) is in its ledger, and the next notifier with the same ledger closes it.
pub struct Notifier {
    queue: Sender<Msg>,
    /// Turns the label of the "Show" action into the window's language; runs on the caller's thread.
    translate: fn(&'static str) -> String,
    /// Takes the channel source out of the loop.
    unhook: Option<Box<dyn FnOnce()>>,
}

impl Notifier {
    /// Connect to the session bus (to the bus at `address` when given: a private bus in tests), follow the signals
    /// of the notification service and call `on_show(key, token)` in the loop when the owner invoked the "default"
    /// or "show" action of a notification this notifier posted. `token` is the XDG activation token the server
    /// handed over just before, if any.
    pub fn new<D: 'static>(
        handle: &LoopHandle<'static, D>,
        app_name: &str,
        desktop_entry: &str,
        address: Option<&str>,
        ledger: Option<PathBuf>,
        mut on_show: impl FnMut(String, Option<String>) + 'static,
    ) -> Result<Notifier, String> {
        let builder = match address {
            Some(address) => Builder::address(address),
            None => Builder::session(),
        };
        let connection = builder.map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(SERVICE)
            .and_then(|b| b.interface(SERVICE))
            .and_then(|b| b.path(PATH))
            .map_err(|e| e.to_string())?
            .build();
        // The subscription exists when `new` returns: a signal sent after it is not missed.
        let signals = MessageIterator::for_match_rule(rule, &connection, None).map_err(|e| e.to_string())?;

        let (shown, shows) = channel::channel::<(String, Option<String>)>();
        let source = handle
            .insert_source(shows, move |event, _, _| {
                if let Event::Msg((key, token)) = event {
                    on_show(key, token);
                }
            })
            .map_err(|e| e.to_string())?;

        let (queue, inbox) = mpsc::channel();
        let relay = queue.clone();
        std::thread::Builder::new()
            .name("notify: signals".into())
            .spawn(move || follow(signals, &relay))
            .map_err(|e| e.to_string())?;
        let worker = Worker {
            connection,
            app_name: app_name.to_owned(),
            desktop_entry: desktop_entry.to_owned(),
            shown,
            ids: HashMap::new(),
            keys: HashMap::new(),
            tokens: HashMap::new(),
            failing: false,
            ledger,
        };
        std::thread::Builder::new()
            .name("notify: worker".into())
            .spawn(move || worker.run(&inbox))
            .map_err(|e| e.to_string())?;
        let handle = handle.clone();
        Ok(Notifier { queue, translate: |text| text.to_owned(), unhook: Some(Box::new(move || handle.remove(source))) })
    }

    /// The label of the notification's action goes through `translate` (the window's language); without it, English.
    #[must_use]
    pub fn translating(mut self, translate: fn(&'static str) -> String) -> Self {
        self.translate = translate;
        self
    }

    /// Post the notification of `key` (a session id), or update it when it has one.
    pub fn show(&self, key: &str, summary: &str, body: &str) {
        let action = (self.translate)(tr_key("Show"));
        let _ = self.queue.send(Msg::Show { key: key.to_owned(), summary: summary.to_owned(), body: body.to_owned(), action });
    }

    /// Close the notification of `key`, if it has one.
    pub fn close(&self, key: &str) {
        let _ = self.queue.send(Msg::Close { key: key.to_owned() });
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        let _ = self.queue.send(Msg::Quit);
        if let Some(unhook) = self.unhook.take() {
            unhook();
        }
    }
}

/// Read the service's signals in the order they come and pass them on. Ends when the connection is closed.
fn follow(signals: MessageIterator, queue: &Sender<Msg>) {
    for message in signals {
        let Ok(message) = message else { break };
        let header = message.header();
        let Some(member) = header.member() else { continue };
        let body = message.body();
        let signal = match member.as_str() {
            "ActivationToken" => body.deserialize::<(u32, String)>().ok().map(|(id, token)| Signal::Token(id, token)),
            "ActionInvoked" => body.deserialize::<(u32, String)>().ok().map(|(id, action)| Signal::Action(id, action)),
            "NotificationClosed" => body.deserialize::<(u32, u32)>().ok().map(|(id, _)| Signal::Closed(id)),
            _ => None,
        };
        if let Some(signal) = signal
            && queue.send(Msg::Signal(signal)).is_err()
        {
            break;
        }
    }
}

/// The owner of the connection and of what the server knows about us.
struct Worker {
    connection: Connection,
    app_name: String,
    desktop_entry: String,
    shown: channel::Sender<(String, Option<String>)>,
    /// key -> the server's id of its notification.
    ids: HashMap<String, u32>,
    /// id -> key, the other way.
    keys: HashMap<u32, String>,
    /// id -> the activation token that came for it and waits for its action.
    tokens: HashMap<u32, String>,
    /// The last call failed and was reported; a success clears it, so a missing server is one line, not a stream.
    failing: bool,
    /// The file that holds the server's ids of the notifications open now, one per line: written with every change of
    /// `ids`, read and closed at the start of the next worker with the same file (a window that was killed left them).
    ledger: Option<PathBuf>,
}

impl Worker {
    fn run(mut self, inbox: &Receiver<Msg>) {
        // What an earlier window left open goes first.
        let left: Vec<u32> = self.ledger.as_ref().and_then(|f| std::fs::read_to_string(f).ok())
            .map(|text| text.lines().filter_map(|l| l.trim().parse().ok()).collect()).unwrap_or_default();
        for id in left {
            self.close_id(id);
        }
        self.write_ledger();
        while let Ok(msg) = inbox.recv() {
            match msg {
                Msg::Show { key, summary, body, action } => { self.show(key, &summary, &body, &action); self.write_ledger(); }
                Msg::Close { key } => {
                    if let Some(id) = self.forget_key(&key) {
                        self.close_id(id);
                    }
                    self.write_ledger();
                }
                Msg::Signal(signal) => { self.signal(signal); self.write_ledger(); }
                Msg::Quit => break,
            }
        }
        let open: Vec<u32> = self.ids.drain().map(|(_, id)| id).collect();
        for id in open {
            self.close_id(id);
        }
        self.write_ledger();
        // The socket goes now, not when the last clone of the connection does (the signal thread holds one).
        let _ = self.connection.clone().close();
    }

    fn report<T>(&mut self, what: &str, result: zbus::Result<T>) -> Option<T> {
        match result {
            Ok(value) => {
                self.failing = false;
                Some(value)
            }
            Err(error) => {
                if !self.failing {
                    eprintln!("rustam: notify: {what}: {error}");
                }
                self.failing = true;
                None
            }
        }
    }

    fn show(&mut self, key: String, summary: &str, body: &str, action: &str) {
        let replaces = self.ids.get(&key).copied().unwrap_or(0);
        let hints: HashMap<&str, Value<'_>> =
            HashMap::from([("urgency", Value::U8(2)), ("desktop-entry", Value::from(self.desktop_entry.as_str()))]);
        let actions = vec!["default", action, "show", action];
        let reply = self.connection.call_method(
            Some(SERVICE),
            PATH,
            Some(SERVICE),
            "Notify",
            &(self.app_name.as_str(), replaces, "dialog-warning", summary, body, actions, hints, 0_i32),
        );
        let id = self
            .report("Notify", reply)
            .and_then(|reply| self.report("Notify reply", reply.body().deserialize::<u32>()));
        if let Some(id) = id {
            if replaces != 0 && replaces != id {
                self.keys.remove(&replaces);
                self.tokens.remove(&replaces);
            }
            self.ids.insert(key.clone(), id);
            self.keys.insert(id, key);
        }
    }

    fn write_ledger(&self) {
        let Some(file) = &self.ledger else { return };
        let text: String = self.ids.values().map(|id| format!("{id}\n")).collect();
        if let Err(error) = file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(file, text)) {
            eprintln!("rustam: notify: {}: {error}", file.display());
        }
    }

    /// Drop what is known of `key`; its id, if it had one.
    fn forget_key(&mut self, key: &str) -> Option<u32> {
        let id = self.ids.remove(key)?;
        self.keys.remove(&id);
        self.tokens.remove(&id);
        Some(id)
    }

    fn close_id(&mut self, id: u32) {
        let reply = self.connection.call_method(Some(SERVICE), PATH, Some(SERVICE), "CloseNotification", &(id,));
        self.report("CloseNotification", reply);
    }

    fn signal(&mut self, signal: Signal) {
        match signal {
            Signal::Token(id, token) => {
                if self.keys.contains_key(&id) {
                    self.tokens.insert(id, token);
                }
            }
            Signal::Action(id, action) => {
                let Some(key) = self.keys.get(&id).cloned() else { return };
                let token = self.tokens.remove(&id).filter(|token| !token.is_empty());
                if action == "default" || action == "show" {
                    let _ = self.shown.send((key, token));
                }
            }
            Signal::Closed(id) => {
                if let Some(key) = self.keys.remove(&id) {
                    self.ids.remove(&key);
                }
                self.tokens.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::HashMap,
        rc::Rc,
        sync::{Arc, Condvar, Mutex},
        time::{Duration, Instant},
    };

    use calloop::EventLoop;
    use zbus::zvariant::OwnedValue;

    use super::*;

    /// A bus of the test's own (`dbus-daemon` on a socket in a folder of its own, activating nothing).
    struct PrivateBus { daemon: std::process::Child, address: String, dir: std::path::PathBuf }
    impl PrivateBus {
        fn start(tag: &str) -> Self {
            use std::io::BufRead;
            let dir = std::env::temp_dir().join(format!("rustam-tray-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let config = dir.join("bus.conf");
            std::fs::write(&config, format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type>\
                 <listen>unix:path={}</listen><auth>EXTERNAL</auth><policy context=\"default\">\
                 <allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy>\
                 </busconfig>\n", dir.join("bus").display())).unwrap();
            let mut daemon = std::process::Command::new("dbus-daemon")
                .args(["--nofork", "--print-address"]).arg(format!("--config-file={}", config.display()))
                .stdout(std::process::Stdio::piped()).spawn().expect("dbus-daemon");
            let mut address = String::new();
            std::io::BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Self { daemon, address: address.trim().to_owned(), dir }
        }
    }
    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            let _ = std::fs::remove_file(self.dir.join("bus"));
            let _ = std::fs::remove_file(self.dir.join("bus.conf"));
            let _ = std::fs::remove_dir(&self.dir);
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    enum Call {
        Notify {
            app_name: String,
            replaces_id: u32,
            app_icon: String,
            summary: String,
            body: String,
            actions: Vec<String>,
            urgency: Option<u8>,
            desktop_entry: Option<String>,
            expire_timeout: i32,
        },
        Close(u32),
    }

    /// What the fake server was asked, with a way to wait for the n-th call.
    #[derive(Default)]
    struct Log { calls: Mutex<Vec<Call>>, changed: Condvar }
    impl Log {
        fn push(&self, call: Call) {
            self.calls.lock().unwrap().push(call);
            self.changed.notify_all();
        }
        fn wait_for(&self, count: usize) -> Vec<Call> {
            let calls = self.calls.lock().unwrap();
            let (calls, timeout) =
                self.changed.wait_timeout_while(calls, Duration::from_secs(10), |c| c.len() < count).unwrap();
            assert!(!timeout.timed_out(), "the server got {} calls, wanted {count}: {calls:?}", calls.len());
            calls.clone()
        }
    }

    struct Server { log: Arc<Log>, next: Mutex<u32> }

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Server {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &self,
            app_name: String,
            replaces_id: u32,
            app_icon: String,
            summary: String,
            body: String,
            actions: Vec<String>,
            hints: HashMap<String, OwnedValue>,
            expire_timeout: i32,
        ) -> u32 {
            let urgency = hints.get("urgency").and_then(|v| v.downcast_ref::<u8>().ok());
            let desktop_entry = hints.get("desktop-entry").and_then(|v| v.downcast_ref::<&str>().ok().map(str::to_owned));
            let id = if replaces_id != 0 {
                replaces_id
            } else {
                let mut next = self.next.lock().unwrap();
                *next += 1;
                *next
            };
            self.log.push(Call::Notify { app_name, replaces_id, app_icon, summary, body, actions, urgency, desktop_entry, expire_timeout });
            id
        }
        fn close_notification(&self, id: u32) {
            self.log.push(Call::Close(id));
        }
    }

    /// The notification service of the test, with a way to send its signals.
    struct Fake { connection: Connection, log: Arc<Log> }
    impl Fake {
        fn start(address: &str) -> Self {
            let log = Arc::new(Log::default());
            let connection = Builder::address(address).unwrap()
                .name(SERVICE).unwrap()
                .serve_at(PATH, Server { log: log.clone(), next: Mutex::new(100) }).unwrap()
                .build().unwrap();
            Fake { connection, log }
        }
        fn emit<B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType>(&self, signal: &str, body: &B) {
            self.connection.emit_signal(None::<&str>, PATH, SERVICE, signal, body).unwrap();
        }
        fn action(&self, id: u32, token: Option<&str>, action: &str) {
            if let Some(token) = token {
                self.emit("ActivationToken", &(id, token));
            }
            self.emit("ActionInvoked", &(id, action));
        }
    }

    type Shown = Rc<RefCell<Vec<(String, Option<String>)>>>;

    struct Rig { bus: PrivateBus, fake: Fake, event_loop: EventLoop<'static, ()>, shown: Shown, notifier: Option<Notifier> }
    impl Rig {
        fn new(tag: &str) -> Self {
            let bus = PrivateBus::start(tag);
            let fake = Fake::start(&bus.address);
            let event_loop = EventLoop::<()>::try_new().unwrap();
            let shown = Shown::default();
            let log = shown.clone();
            let notifier = Notifier::new(&event_loop.handle(), "rustam", "rustam", Some(&bus.address), None, move |key, token| {
                log.borrow_mut().push((key, token));
            }).unwrap();
            Rig { bus, fake, event_loop, shown, notifier: Some(notifier) }
        }
        fn notifier(&self) -> &Notifier {
            self.notifier.as_ref().unwrap()
        }
        /// Run the loop until `count` calls of on_show have come.
        fn until_shown(&mut self, count: usize) -> Vec<(String, Option<String>)> {
            let end = Instant::now() + Duration::from_secs(10);
            while self.shown.borrow().len() < count {
                assert!(Instant::now() < end, "on_show came {} times, wanted {count}", self.shown.borrow().len());
                self.event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()).unwrap();
            }
            self.shown.borrow().clone()
        }
    }

    fn notify(replaces_id: u32, summary: &str, body: &str) -> Call {
        Call::Notify {
            app_name: "rustam".into(),
            replaces_id,
            app_icon: "dialog-warning".into(),
            summary: summary.into(),
            body: body.into(),
            actions: ["default", "Show", "show", "Show"].map(String::from).into(),
            urgency: Some(2),
            desktop_entry: Some("rustam".into()),
            expire_timeout: 0,
        }
    }

    #[test]
    fn show_sends_the_arguments_and_a_second_show_replaces_the_first() {
        let rig = Rig::new("notify-show");
        rig.notifier().show("s1", "A asks permission", "ls -l");
        let calls = rig.fake.log.wait_for(1);
        assert_eq!(calls[0], notify(0, "A asks permission", "ls -l"));
        rig.notifier().show("s1", "A asks permission", "rm x");
        let calls = rig.fake.log.wait_for(2);
        // the fake gave the first one id 101
        assert_eq!(calls[1], notify(101, "A asks permission", "rm x"));
        // another key is another notification
        rig.notifier().show("s2", "B asks permission", "pwd");
        assert_eq!(rig.fake.log.wait_for(3)[2], notify(0, "B asks permission", "pwd"));
        drop(rig.bus);
    }

    #[test]
    fn close_closes_the_keys_notification_and_an_unknown_key_sends_nothing() {
        let rig = Rig::new("notify-close");
        rig.notifier().close("nobody");
        rig.notifier().show("s1", "A", "x");
        // the worker is in order: the close of an unknown key had its turn before this show was posted
        assert_eq!(rig.fake.log.wait_for(1), [notify(0, "A", "x")]);
        rig.notifier().close("s1");
        assert_eq!(rig.fake.log.wait_for(2)[1], Call::Close(101));
        // forgotten: a second close sends nothing, a new show posts anew
        rig.notifier().close("s1");
        rig.notifier().show("s1", "A", "y");
        let calls = rig.fake.log.wait_for(3);
        assert_eq!(calls[2], notify(0, "A", "y"));
        assert_eq!(calls.len(), 3);
    }

    #[test]
    fn the_token_and_the_action_reach_on_show_through_the_loop() {
        let mut rig = Rig::new("notify-action");
        rig.notifier().show("s1", "A", "x");
        rig.notifier().show("s2", "B", "y");
        rig.fake.log.wait_for(2);
        // an id this notifier did not post: ignored (and its token with it)
        rig.fake.action(999, Some("stranger"), "default");
        // s1 (id 101): token, then the default action
        rig.fake.action(101, Some("tok-1"), "default");
        // s2 (id 102): the "show" action without a token; an unknown action does nothing
        rig.fake.action(102, None, "other");
        rig.fake.action(102, None, "show");
        assert_eq!(rig.until_shown(2), [("s1".to_owned(), Some("tok-1".to_owned())), ("s2".to_owned(), None)]);
        // the token was used up: the next action of s1 has none
        rig.fake.action(101, None, "default");
        assert_eq!(rig.until_shown(3)[2], ("s1".to_owned(), None));
    }

    #[test]
    fn a_closed_notification_is_forgotten_and_the_next_show_posts_anew() {
        let mut rig = Rig::new("notify-closed");
        rig.notifier().show("s1", "A", "x");
        rig.notifier().show("s2", "B", "y");
        rig.fake.log.wait_for(2);
        // the server closed s1's notification (the owner dismissed it); s2's action after it proves the signal
        // was taken, as signals come in the order they were sent
        rig.fake.emit("NotificationClosed", &(101_u32, 2_u32));
        rig.fake.action(102, None, "default");
        rig.until_shown(1);
        rig.notifier().show("s1", "A", "z");
        assert_eq!(rig.fake.log.wait_for(3)[2], notify(0, "A", "z"));
        // the dismissed one is not closed again by the notifier
        rig.notifier().close("s2");
        assert_eq!(rig.fake.log.wait_for(4)[3], Call::Close(102));
    }

    #[test]
    fn dropping_the_notifier_closes_what_it_still_has() {
        let mut rig = Rig::new("notify-drop");
        rig.notifier().show("s1", "A", "x");
        rig.notifier().show("s2", "B", "y");
        rig.fake.log.wait_for(2);
        drop(rig.notifier.take());
        let calls = rig.fake.log.wait_for(4);
        let mut closed: Vec<_> = calls[2..].to_vec();
        closed.sort_by_key(|c| format!("{c:?}"));
        assert_eq!(closed, [Call::Close(101), Call::Close(102)]);
        // its channel source left the loop with it
        rig.event_loop.dispatch(Some(Duration::from_millis(10)), &mut ()).unwrap();
    }

    #[test]
    fn no_notification_service_is_a_failed_call_not_a_panic() {
        let bus = PrivateBus::start("notify-none");
        let event_loop = EventLoop::<()>::try_new().unwrap();
        let notifier = Notifier::new(&event_loop.handle(), "rustam", "rustam", Some(&bus.address), None, |_, _| {}).unwrap();
        notifier.show("s1", "A", "x");
        notifier.close("s1");
        drop(notifier);
    }

    /// A window that was killed leaves its notification open; the next window with the same ledger closes it first.
    #[test]
    fn what_a_killed_window_left_open_is_closed_by_the_next_one() {
        let bus = PrivateBus::start("notify-ledger");
        let fake = Fake::start(&bus.address);
        let event_loop = EventLoop::<()>::try_new().unwrap();
        let ledger = std::env::temp_dir().join(format!("rustam-notify-ledger-{}", std::process::id()));
        let _ = std::fs::remove_file(&ledger);
        let first = Notifier::new(&event_loop.handle(), "rustam", "rustam", Some(&bus.address), Some(ledger.clone()), |_, _| {}).unwrap();
        first.show("s1", "A", "x");
        fake.log.wait_for(1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&ledger).unwrap_or_default().trim() != "101" {
            assert!(Instant::now() < deadline, "the ledger holds the open id");
            std::thread::yield_now();
        }
        // Killed: no drop, nothing closed.
        std::mem::forget(first);
        let second = Notifier::new(&event_loop.handle(), "rustam", "rustam", Some(&bus.address), Some(ledger.clone()), |_, _| {}).unwrap();
        assert_eq!(fake.log.wait_for(2)[1], Call::Close(101));
        drop(second);
        let _ = std::fs::remove_file(&ledger);
    }
}
