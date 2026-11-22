//! The tray item on the session bus: translation of the old hub's `ui/tray.rs` (gio -> zbus).
//!
//! A StatusNotifierItem whose icon is the hub's status icon — plain when nothing runs (a theme icon, by name), a
//! picture otherwise (sent as `IconPixmap`; the name is then empty, which is how a host is told to use the pixels);
//! `NewIcon` tells the host when the picture changes. Left click (`Activate`) goes into the event loop through a
//! channel. The item re-registers whenever a StatusNotifierWatcher appears (a restarted panel), by the bus's own
//! `NameOwnerChanged` signal, not by a timer.
use std::{
    any::Any,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
};

use calloop::channel::Sender;
use zbus::{
    blocking::{Connection, connection::Builder},
    export::futures_core::Stream,
};

use crate::icon::Picture;

const IFACE: &str = "org.kde.StatusNotifierItem";
const PATH: &str = "/StatusNotifierItem";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

/// What the properties answer: `name` and `pixmaps` — exactly one of them is non-empty.
#[derive(Debug)]
pub(crate) struct State {
    name: String,
    pixmaps: Pixmaps,
    tooltip: String,
}

/// What changed: which signals the host needs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Changed {
    pub icon: bool,
    pub tooltip: bool,
}

impl State {
    pub(crate) fn new(name: &str, tooltip: &str) -> Self {
        Self { name: name.to_owned(), pixmaps: Vec::new(), tooltip: tooltip.to_owned() }
    }

    /// The same name or tooltip again changes nothing; a picture in pixels is always taken as new (the caller sends
    /// one only when it differs from the last).
    pub(crate) fn apply(&mut self, picture: Picture, tooltip: &str) -> Changed {
        let icon = match picture {
            Picture::Name(name) => {
                let new = self.name != name;
                self.name = name;
                self.pixmaps = Vec::new();
                new
            }
            Picture::Pixels { side, argb } => {
                self.pixmaps = vec![(side, side, argb)];
                self.name.clear();
                true
            }
        };
        let changed_tooltip = self.tooltip != tooltip;
        tooltip.clone_into(&mut self.tooltip);
        Changed { icon, tooltip: changed_tooltip }
    }
}

/// The activation token the panel hands over before a click (`ProvideXdgActivationToken`): the last one sent, good
/// for one click. An empty string is no token.
#[derive(Debug, Default)]
pub(crate) struct TokenSlot(Option<String>);

impl TokenSlot {
    /// Remember `token`, replacing the previous one; an empty string clears the slot.
    pub(crate) fn provide(&mut self, token: &str) {
        self.0 = (!token.is_empty()).then(|| token.to_owned());
    }

    /// Hand the token out; the slot is empty afterwards.
    pub(crate) fn take(&mut self) -> Option<String> {
        self.0.take()
    }
}

/// The bus object: constant properties, the shared `State` and the way to the event loop.
struct Interface {
    id: String,
    title: String,
    state: Arc<Mutex<State>>,
    token: Mutex<TokenSlot>,
    activations: Sender<Option<String>>,
}

impl Interface {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn token(&self) -> MutexGuard<'_, TokenSlot> {
        self.token.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A click: the token that came before it goes into the loop with it.
    fn click(&self) {
        let token = self.token().take();
        let _ = self.activations.send(token);
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Interface {
    #[zbus(property)]
    fn category(&self) -> String {
        "ApplicationStatus".to_owned()
    }
    #[zbus(property)]
    fn id(&self) -> String {
        self.id.clone()
    }
    #[zbus(property)]
    fn title(&self) -> String {
        self.title.clone()
    }
    #[zbus(property)]
    fn status(&self) -> String {
        "Active".to_owned()
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> String {
        self.state().name.clone()
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps {
        self.state().pixmaps.clone()
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        String::new()
    }
    #[zbus(property)]
    fn overlay_icon_name(&self) -> String {
        String::new()
    }
    #[zbus(property)]
    fn attention_icon_name(&self) -> String {
        self.state().name.clone()
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Pixmaps {
        self.state().pixmaps.clone()
    }
    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Pixmaps {
        Vec::new()
    }
    #[zbus(property)]
    fn attention_movie_name(&self) -> String {
        String::new()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Pixmaps, String, String) {
        (self.id.clone(), Vec::new(), self.title.clone(), self.state().tooltip.clone())
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    fn provide_xdg_activation_token(&self, token: &str) {
        self.token().provide(token);
    }
    fn activate(&self, _x: i32, _y: i32) {
        self.click();
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.click();
    }
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_title(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_icon(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_attention_icon(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_overlay_icon(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_status(emitter: &zbus::object_server::SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

/// What the item is called.
#[derive(Clone, Debug)]
pub struct ItemConfig {
    /// The `Id` property.
    pub id: String,
    /// The `Title` property.
    pub title: String,
    /// The plain icon's theme name, shown until the first picture is given.
    pub icon_name: String,
    /// A well-known bus name to take (a trial build uses its own). `None`: only the connection's unique name.
    pub bus_name: Option<String>,
}

/// The item on the bus. Dropping it ends the watch and closes the connection, so the item's names leave the bus (and
/// the panel's host removes the icon) before `drop` returns.
pub struct Item {
    connection: Connection,
    state: Arc<Mutex<State>>,
    /// The watch task; dropping it cancels the task. `None` once `drop` has ended it.
    watch: Option<Box<dyn Any>>,
}

impl Drop for Item {
    fn drop(&mut self) {
        drop(self.watch.take());
        // The socket is shut down here, not when the last clone of the connection goes: the bus sees the peer leave.
        let _ = self.connection.clone().close();
    }
}

impl Item {
    /// Put the item on the bus; `activations` gets a message on every click, with the activation token the panel
    /// sent before it (`None`: none came).
    pub fn new(config: &ItemConfig, activations: Sender<Option<String>>) -> Result<Self, String> {
        Self::on(Builder::session(), config, activations)
    }

    /// `new` on the bus that `bus` connects to (the session bus; a private bus in tests).
    fn on(bus: zbus::Result<Builder<'_>>, config: &ItemConfig, activations: Sender<Option<String>>) -> Result<Self, String> {
        let state = Arc::new(Mutex::new(State::new(&config.icon_name, &config.title)));
        let object = Interface {
            id: config.id.clone(),
            title: config.title.clone(),
            state: state.clone(),
            token: Mutex::default(),
            activations,
        };
        let mut builder = bus.map_err(|e| e.to_string())?;
        if let Some(name) = &config.bus_name {
            builder = builder.name(name.as_str()).map_err(|e| e.to_string())?;
        }
        let connection = builder
            .serve_at(PATH, object)
            .map_err(|e| e.to_string())?
            .build()
            .map_err(|e| e.to_string())?;
        let who = match (&config.bus_name, connection.inner().unique_name()) {
            (Some(name), _) => name.clone(),
            (None, Some(unique)) => unique.to_string(),
            (None, None) => return Err("tray: the connection has no name".to_owned()),
        };
        let inner = connection.inner().clone();
        let watch = inner.executor().spawn(watch_watcher(inner.clone(), who), "tray: watcher");
        Ok(Self { connection, state, watch: Some(Box::new(watch)) })
    }

    /// Show `picture` with `tooltip` as the item's description. One signal per picture: the host answers each signal
    /// with a read of every property (the attention icon, which mirrors the icon, is read with them; the item's
    /// status is always Active).
    pub fn show(&self, picture: Picture, tooltip: &str) {
        let changed = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apply(picture, tooltip);
        if changed.icon {
            self.emit("NewIcon");
        }
        if changed.tooltip {
            self.emit("NewToolTip");
        }
    }

    fn emit(&self, signal: &str) {
        let _ = self.connection.emit_signal(None::<&str>, PATH, IFACE, signal, &());
    }
}

/// Register at the watcher now and again whenever a (new) watcher takes the name. The subscription is made before
/// the first registration, so a watcher that appears in between is not missed.
async fn watch_watcher(connection: zbus::Connection, who: String) {
    let Ok(bus) = zbus::fdo::DBusProxy::new(&connection).await else { return };
    let Ok(mut owners) = bus.receive_name_owner_changed_with_args(&[(0, WATCHER)]).await else { return };
    register(&connection, &who).await;
    while let Some(change) = std::future::poll_fn(|cx| Pin::new(&mut owners).poll_next(cx)).await {
        // (name, old owner, new owner): a new owner is a watcher that has just come up
        if change.args().is_ok_and(|args| args.new_owner().is_some()) {
            register(&connection, &who).await;
        }
    }
}

async fn register(connection: &zbus::Connection, who: &str) {
    let reply = connection
        .call_method(Some(WATCHER), WATCHER_PATH, Some(WATCHER), "RegisterStatusNotifierItem", &(who,))
        .await;
    // no watcher on the bus (a desktop without a tray) is not worth a line
    if let Err(error) = reply {
        let absent = matches!(&error, zbus::Error::MethodError(name, _, _)
            if name.as_str().ends_with(".ServiceUnknown") || name.as_str().ends_with(".NameHasNoOwner"));
        if !absent {
            eprintln!("tray: RegisterStatusNotifierItem: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn a_dropped_item_has_left_the_bus_when_drop_returns() {
        let bus = PrivateBus::start("item");
        let name = "dev.rustam.TrayItemTest";
        let observer = Builder::address(bus.address.as_str()).unwrap().build().unwrap();
        let mut owners = zbus::blocking::fdo::DBusProxy::new(&observer).unwrap()
            .receive_name_owner_changed_with_args(&[(0, name)]).unwrap();
        let config = ItemConfig { id: "t".into(), title: "T".into(), icon_name: "x".into(), bus_name: Some(name.into()) };
        let (sender, _clicks) = calloop::channel::channel();
        let item = Item::on(Builder::address(bus.address.as_str()), &config, sender).unwrap();
        let first = owners.next().expect("the item took its name");
        assert!(first.args().unwrap().new_owner().is_some());
        drop(item);
        let (told, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = told.send(owners.next().map(|c| c.args().map(|a| a.new_owner().is_none()))); });
        let left = seen.recv_timeout(std::time::Duration::from_secs(10)).expect("the name never left the bus");
        assert!(matches!(left, Some(Ok(true))));
    }

    #[test]
    fn a_token_is_taken_once_and_the_next_click_has_none() {
        let mut slot = TokenSlot::default();
        assert_eq!(slot.take(), None, "no token was provided");
        slot.provide("tok-1");
        assert_eq!(slot.take().as_deref(), Some("tok-1"));
        assert_eq!(slot.take(), None, "a token is good for one click");
    }

    #[test]
    fn an_empty_token_is_none_and_a_new_one_replaces_the_old() {
        let mut slot = TokenSlot::default();
        slot.provide("");
        assert_eq!(slot.take(), None);
        slot.provide("old");
        slot.provide("new");
        assert_eq!(slot.take().as_deref(), Some("new"));
        slot.provide("stale");
        slot.provide("");
        assert_eq!(slot.take(), None, "an empty string clears the remembered token");
    }

    #[test]
    fn name_and_pixels_exclude_each_other_and_signals_follow_changes() {
        let mut state = State::new("plain", "Nothing running");
        // the same name and tooltip again: nothing to tell the host
        assert_eq!(state.apply(Picture::Name("plain".into()), "Nothing running"), Changed { icon: false, tooltip: false });
        // a picture: the name goes empty, the pixels are the answer
        let changed = state.apply(Picture::Pixels { side: 2, argb: vec![1; 16] }, "Working");
        assert_eq!(changed, Changed { icon: true, tooltip: true });
        assert!(state.name.is_empty() && state.pixmaps == vec![(2, 2, vec![1; 16])]);
        // a picture in pixels is always new, even the same one
        assert!(state.apply(Picture::Pixels { side: 2, argb: vec![1; 16] }, "Working").icon);
        // back to the name: the pixels go
        assert!(state.apply(Picture::Name("plain".into()), "Working").icon);
        assert!(state.pixmaps.is_empty() && state.name == "plain");
    }
}
