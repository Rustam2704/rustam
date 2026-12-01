mod app;
mod anim;
mod clock;
mod demo;
mod fonts;
mod guard;
mod kinetic;
mod migrate;
mod takeover;
mod term;
mod timing;
mod ui;
mod wl;
use rustam_panel::render as panel_render;

use app::Cx;
use demo::Demo;
use anim::RenderStats;
use ui::{Ui, UiStats, parse_script};
use ui::model::Model;
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::error::Error;
use std::time::Duration;
use term::Pane;
use rustam_instance::{Claim, Command, Handover, Instance, Request, Sent};

struct Options {
    blink: f64,
    stats: bool,
    exit_after: Option<Duration>,
    blink_on_start: bool,
    demo: bool,
    sample: bool,
    freeze_anim: bool,
    no_cursor_shape: bool,
    /// `--client-decorations`: the window asks for and shows its own frame, whatever the compositor says.
    client_decorations: bool,
    script: Vec<ui::ScriptAction>,
    attach: Option<String>,
    take: bool,
    /// `--take-over`: the previous window started this one to take its place (`takeover.rs`, the child's side).
    take_over: bool,
    instance: Option<String>,
    tray: bool,
    commands: Vec<Command>,
    /// `--ui-font desktop|NAME`; none: `fonts::DEFAULT_UI`.
    ui_font: fonts::UiFont,
}
/// The text of `--help`. `--take-over` is how a window starts its successor; it is not for the owner to type, so it
/// has this one line and no place in the usage line.
fn help_text() -> String {
    let mut text = String::from(
                    "rustam — Wayland window\n\nUsage: rustam [--attach ID [--take]] [--sample] [--freeze-anim] [--ui-font desktop|NAME] [--demo] [--instance NAME] [--tray] [--select DIR] [--open-new DIR] [--open-resume DIR ID] [--quit] [--close-tab ID] [--script ACTIONS] [--exit-after S] [--stats]\n\nOptions:\n  --attach ID       Show one terminal view of the session\n  --take            Take the terminal view from another window\n  --instance NAME   A separate window of its own: its own name on the bus and window-NAME.json instead of window.json (for tests)\n  --tray            Put an icon in the tray that glows while a session works; the main window (no --instance) always has it (not in the --sample, --demo and --attach modes)
  --select DIR      Show the project of DIR (an open window takes it; so do --open-new and --open-resume)\n  --open-new DIR    Select the project of DIR and start a session in it, as the + button does\n  --open-resume DIR ID  Select the project of DIR and start a session that resumes the Claude conversation ID\n  --quit            Tell the running window to leave (as Ctrl+Q) and return when it is gone; opens no window\n  --close-tab ID    Close the tab of session or conversation ID in the running window, as its close control does; opens no window\n  --sample          Show built-in sample projects instead of the hub data\n  --freeze-anim     Draw status dots as a still first frame; no animation clock\n  --ui-font desktop|NAME  Draw the interface in the desktop's font (desktop) or in NAME; without it: DejaVu Sans\n  --demo           Show the old animation demo\n  --script ACTIONS  Semicolon-separated actions: select-project N;select-session N;scroll-projects DY;hover X,Y;new-session;type TEXT (\\n is Enter);resume-tab;drop-tab;wait MS (N is zero-based)\n  --exit-after S    Exit after S seconds\n  --stats           Print statistics\n  --blink N         Demo animation ticks per second (default: 5)\n  --blink-on-start  Start demo animations immediately\n  --help            Show this help\n  --version, -V     Print the name and the version"
    );
    text.push_str("\n  --no-cursor-shape  Do not use wp_cursor_shape_v1 (test of the cursor-theme path)\n  --client-decorations  Draw the window's own frame even where the compositor draws one (test of the frame GNOME needs)\n  --take-over        (used by rustam itself)\n  --guard            (used by rustam itself)\n");
    text
}
/// The options of the old hub (`--select`, `--open-new`, `--open-resume`) and `--instance` are taken by `rustam-instance`;
/// the rest are the window's own.
fn parse(args: impl IntoIterator<Item = String>, cwd: &Path) -> Result<Option<Options>, String> {
    let mut out = Options {
        blink: 5.0,
        stats: false,
        exit_after: None,
        blink_on_start: false,
        demo: false,
        sample: false,
        freeze_anim: false,
        no_cursor_shape: false,
        client_decorations: false,
        script: Vec::new(),
        attach: None,
        take: false,
        take_over: false,
        instance: None,
        tray: false,
        commands: Vec::new(),
        ui_font: fonts::UiFont::Default,
    };
    let cli = rustam_instance::parse_cli(args, cwd)?;
    out.commands = cli.commands;
    out.instance = cli.instance;
    let mut args = cli.rest.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{}", help_text());
                return Ok(None);
            }
            "--stats" => out.stats = true,
            "--attach" => out.attach = Some(args.next().ok_or("--attach needs ID")?),
            "--take" => out.take = true,
            "--take-over" => out.take_over = true,
            "--tray" => out.tray = true,
            "--demo" => out.demo = true,
            "--sample" => out.sample = true,
            "--freeze-anim" => out.freeze_anim = true,
            "--no-cursor-shape" => out.no_cursor_shape = true,
            "--client-decorations" => out.client_decorations = true,
            "--ui-font" => out.ui_font = fonts::UiFont::parse(&args.next().ok_or("--ui-font needs a family name or desktop")?)?,
            "--script" => out.script = parse_script(&args.next().ok_or("--script needs ACTIONS")?)?,
            "--blink-on-start" => out.blink_on_start = true,
            "--blink" => {
                let raw = args.next().ok_or("--blink needs N")?;
                out.blink = raw.parse::<f64>().map_err(|_| "invalid --blink value")?;
                if !out.blink.is_finite() || out.blink <= 0.0 {
                    return Err("--blink must be positive and finite".into());
                }
            }
            "--exit-after" => {
                let raw = args.next().ok_or("--exit-after needs S")?;
                let secs = raw
                    .parse::<f64>()
                    .map_err(|_| "invalid --exit-after value")?;
                if !secs.is_finite() || secs < 0.0 {
                    return Err("--exit-after must be nonnegative and finite".into());
                }
                out.exit_after = Some(Duration::from_secs_f64(secs));
            }
            // As in the old hub: a key it does not know is passed over.
            _ => {}
        }
    }
    if out.take && out.attach.is_none() { return Err("--take needs --attach".into()); }
    // The next window is the main window (or a stand's window with its own name): no other mode, nothing that only talks
    // to a window that runs.
    if out.take_over && (out.attach.is_some() || out.demo || out.sample || out.commands.iter().any(Command::is_control)) {
        return Err("--take-over starts a window and takes no other mode".into());
    }
    Ok(Some(out))
}
/// `--version` or `-V` anywhere among the keys: the name and the version are printed and nothing else is done (as in
/// the old hub, before any other key is read and before the display is reached).
fn wants_version(args: &[String]) -> bool { args.iter().any(|arg| arg == "--version" || arg == "-V") }
fn version() -> String { rustam_proto::build::Build::own().line("rustam") }
/// `--take-over` anywhere among the keys: this process was started by the window it replaces, and must take its marks
/// socket off standard input before anything else is done (`takeover::receive`).
fn wants_take_over(args: &[String]) -> bool { args.iter().any(|arg| arg == "--take-over") }
/// The token that the launcher gave this process to ask for the focus. It is taken out of the environment, so the
/// programs that this process starts do not inherit it.
fn take_activation_token() -> Option<String> {
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    // SAFETY: called at the start of `main`, before this process has started any thread.
    unsafe { std::env::remove_var("XDG_ACTIVATION_TOKEN") };
    token
}
/// The one-window rule: take the bus name before the window exists, or give the commands to the window that has it.
impl wl::Leaving for rustam_instance::Instance<'static, wl::Win> {
    fn closing(&mut self) { rustam_instance::Instance::closing(self); }
    fn release(&mut self) -> Result<(), String> { rustam_instance::Instance::release(self) }
}
fn single_instance(instance: Option<String>, own: Request, inbox: ui::Inbox) -> wl::BeforeWindow {
    Box::new(move |handle| {
        let claim = rustam_instance::claim(handle, instance.as_deref(), own, move |request, answer| inbox.borrow_mut().push((request, answer)), wl::Win::bus_lost)?;
        Ok(match claim {
            Claim::First(first) => Some(Box::new(first) as wl::Guard),
            Claim::Forwarded => None,
        })
    })
}
/// `single_instance` for a window that takes over from the one that runs (`--take-over`): it never forwards its launch
/// (the owner of the name is the window that started it and waits for it) and asks for the name with queueing; the
/// window's `name_acquired` hears when the bus gives it (`takeover::Child`). Its own request (the token) is served as ever.
fn queued_instance(instance: Option<String>, own: Request, inbox: ui::Inbox) -> wl::BeforeWindow {
    Box::new(move |handle| {
        let queued = rustam_instance::claim_queued(handle, instance.as_deref(), own, move |request, answer| inbox.borrow_mut().push((request, answer)), wl::Win::bus_lost, wl::Win::name_acquired)?;
        Ok(Some(Box::new(queued.instance) as wl::Guard))
    })
}
/// What the import-error window keeps alive: its claim of the bus name, and the `Handover` that holds the calls of the
/// launches that reach it meanwhile. The window knows whether the move worked (`end`) before it leaves, so the guard
/// settles the held calls when the window starts to leave (`closing`): taken when it worked, an error when it did not.
struct ImportGuard { instance: Instance<'static, wl::Win>, handover: Handover, end: migrate::End }
impl wl::Leaving for ImportGuard {
    fn closing(&mut self) {
        if self.end.borrow().is_some() { self.handover.imported(); }
        self.instance.closing();
    }
    fn release(&mut self) -> Result<(), String> { self.instance.release() }
}
/// `single_instance` for the import-error window: the same name, but the calls that come are kept in `handover` and
/// not answered until it is settled whether the main window takes them.
fn import_instance(own: Request, inbox: ui::Inbox, handover: Handover, end: migrate::End) -> wl::BeforeWindow {
    Box::new(move |handle| {
        let claim = rustam_instance::claim_import(handle, own, handover.clone(), move |request, answer| inbox.borrow_mut().push((request, answer)), wl::Win::bus_lost)?;
        Ok(match claim {
            Claim::First(instance) => Some(Box::new(ImportGuard { instance, handover, end }) as wl::Guard),
            Claim::Forwarded => None,
        })
    })
}
/// A control launch (`--quit`, `--close-tab ID`) only talks to the window that runs; it is not a window and does not
/// touch the state, the data or the display. The modes that show something else (`--attach`, `--demo`, `--sample`) are not it.
fn is_control_launch(options: &Options) -> bool {
    options.attach.is_none() && !options.demo && !options.sample && options.commands.iter().any(Command::is_control)
}
/// Serves a control launch: hands its commands to the window and prints nothing on success. No window: `--quit` has
/// nothing to do (exit code 0), `--close-tab` failed (exit code 1); both say so on stderr. For `--quit`, `send` returns
/// only when the window has left the bus. A `--close-tab` the window refused (no such tab, or it cannot be closed now)
/// comes back as `send`'s error with the window's reason: `main` prints it and exits with 1.
fn serve_control(options: &Options) -> Result<(), Box<dyn Error>> {
    let request = Request { commands: options.commands.clone(), activation_token: None };
    match rustam_instance::send(options.instance.as_deref(), &request)? {
        Sent::Delivered => Ok(()),
        Sent::NoWindow => {
            eprintln!("rustam: no window is running");
            if options.commands.iter().any(|c| matches!(c, Command::CloseTab(_))) { std::process::exit(1); }
            Ok(())
        }
    }
}
/// How the import phase of the start ended.
enum Import {
    /// The old hub's data is in rustam (or there was none to move): go on. The commands that other launches handed to
    /// the import-error window meanwhile come along, to be served by the main window.
    Done(Vec<Command>),
    /// The import-error window was left without a move (Quit, the close button, a signal, or the launch was handed to a
    /// window that was already there): start nothing.
    Quit,
}
/// Phase one of the start of the main window: the one-time import (`migrate.rs`). When it fails, a window of its own
/// (`ui/import_gate.rs`) shows the error with Retry and Quit, on an empty model, with no state file, no live data and
/// no tray, and holds the bus name like the main window, so a second launch raises it. Phase two (the main window)
/// starts only after a move that worked.
///
/// `script`: the launch's `--script` goes to the import-error window when it opens (its steps `import-retry` and
/// `import-quit` act there); the main window that follows a retry then starts without one.
#[allow(clippy::too_many_arguments)]
fn import_phase(places: &Arc<rustam_data::load::Places>, state: &Path, token: &Option<String>, render_stats: &Arc<RenderStats>, ui_font: &fonts::UiFont, script: &mut Vec<ui::ScriptAction>, exit_after: Option<Duration>, no_cursor_shape: bool, client_decorations: bool) -> Result<Import, Box<dyn Error>> {
    let dirs = migrate::Dirs::from_places(places, state.to_path_buf());
    let (outcome, carried) = match migrate::run(&dirs) {
        Ok(outcome) => (outcome, Vec::new()),
        Err(e) => {
            eprintln!("rustam: the import from Demon Watcher failed: {e}");
            let end: migrate::End = Rc::new(RefCell::new(None));
            // What the launches that come while this window is open ask for is kept in `handover`, in arrival order, by
            // the instance's claim itself (not by what the window's loop has dispatched by the time it leaves); the
            // window's own inbox only shows it a `--quit`. The calls are answered when the window leaves: taken when the
            // move worked (the main window serves the commands), an error when it did not (see `ImportGuard`).
            let inbox: ui::Inbox = Rc::new(RefCell::new(Vec::new()));
            let handover = Handover::new();
            let mut cx = Cx::new(clock::now());
            let mut ui = Ui::with_places(places.clone(), Model::default(),Arc::new(UiStats::default()), render_stats.clone(), std::mem::take(script));
            ui.set_inbox(inbox.clone());
            ui.import_gate(migrate::Gate::new(dirs, &e, end.clone()), &mut cx);
            ui.initial(&mut cx);
            let before = import_instance(Request { commands: Vec::new(), activation_token: token.clone() }, inbox, handover.clone(), end.clone());
            // `--exit-after` ends this window too (a test's window must not wait for an answer for ever).
            wl::run(Box::new(ui), cx, exit_after, before, ui_font, no_cursor_shape, client_decorations, None)?;
            let Some(outcome) = end.borrow_mut().take() else { return Ok(Import::Quit) };
            (outcome, handover.requests().into_iter().flat_map(|request| request.commands).collect())
        }
    };
    if let Some(line) = outcome.line() {
        eprintln!("{line}");
    }
    // Before anything reads the config: the roots of a config that came from the old hub (`migrate::carry_roots`). A
    // failure is said and the start goes on; the next start tries again.
    let dirs = migrate::Dirs::from_places(places, state.to_path_buf());
    match migrate::carry_roots(&dirs) {
        Ok(true) => eprintln!("rustam: the former project roots were written to {}", places.paths.config.join("config.toml").display()),
        Ok(false) => {}
        Err(e) => eprintln!("rustam: the former project roots could not be written to the config: {e}"),
    }
    // Before the store reads the trash and the usage ring its saved answer (`migrate::carry_trash_and_usage`). A
    // failure is said and the start goes on; the next start tries again.
    match migrate::carry_trash_and_usage(&dirs) {
        Ok(Some(carried)) => eprintln!(
            "rustam: copied {} trash entries{} from Demon Watcher",
            carried.trash_entries,
            if carried.usage { " and the saved Claude usage" } else { "" }
        ),
        Ok(None) => {}
        Err(e) => eprintln!("rustam: the trash or the saved usage of Demon Watcher could not be copied: {e}"),
    }
    Ok(Import::Done(carried))
}
/// SIGTERM, SIGINT and SIGHUP are held for this thread from here on, before the process has started any thread (the
/// data loader, the bus, the workers): every thread started later inherits the mask, so such a signal can only wait for
/// the window's signal source (`wl::window::run`), which reads it as an event and leaves through `leave`. Held only by
/// `wl::run`, as before, a thread started earlier (the first data load) stood without the mask, and a signal the kernel
/// gave to it ended the process at once: no state written, helpers left behind. A program the window starts does not
/// keep the mask: the standard library clears it in the child.
fn hold_exit_signals() {
    // SAFETY: plain calls on a set of this stack frame; called before the process has a second thread.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] { libc::sigaddset(&mut set, signal); }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}
/// A failed start says why in one readable line (`rustam: …`, the error's own text) and exits with 1; returned from
/// `main` as it is, the error was printed in its debug form (`Error: "…"`, `Error: NoCompositor`).
fn main() -> std::process::ExitCode {
    timing::start();
    match start() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rustam: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
/// The owner's window started from an installed build makes the rest of the install true for it (the links in bin, the
/// desktop entry, the icons) and removes the builds nothing uses. One short thread, once per start: it takes the lock only
/// when nobody else holds it (an install that runs does the same itself), tells nothing to the window and is not waited for.
fn keep_layout_true() {
    let spawned = std::thread::Builder::new().name("install".into()).spawn(|| {
        if let Err(error) = make_layout_true() { eprintln!("rustam: install: {error}") }
    });
    if let Err(error) = spawned { eprintln!("rustam: install: {error}") }
}

fn make_layout_true() -> std::io::Result<()> {
    use rustam_update::layout::{self, Dirs, Lock, Origin};
    // The folders cannot be told from this environment (a stand with a data folder of its own): nothing here is this
    // window's to keep true.
    let dirs = match Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name)) {
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => return Ok(()),
        dirs => dirs?,
    };
    if layout::origin(&dirs, &std::env::current_exe()?) == Origin::Outside { return Ok(()) }
    let Some(lock) = Lock::try_take(&dirs)? else { return Ok(()) };
    layout::make_true(&dirs, &lock)?;
    let removed = layout::collect(&dirs, &lock)?;
    // the plugin folders of the removed builds go with them
    rustam_client::plugin::forget(&removed).map_err(std::io::Error::other)
}
fn start() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if wants_version(&args) {
        println!("{}", version());
        return Ok(());
    }
    // The watch over a build on trial (`guard.rs`): no window, nothing of the window's start.
    if args.first().map(String::as_str) == Some("--guard") { return guard::run(&args[1..]); }
    // Before anything else is done, before any thread exists and before anything is started: the marks socket leaves
    // standard input, so no program this process starts inherits it (`takeover::receive`).
    let received = if wants_take_over(&args) { Some(takeover::receive()?) } else { None };
    let token = take_activation_token();
    let cwd = std::env::current_dir()?;
    let Some(mut options) = parse(args, &cwd).map_err(|e| format!("{e}; try --help"))? else {
        return Ok(());
    };
    if is_control_launch(&options) { return serve_control(&options); }
    hold_exit_signals();
    // The folders of the program, built once: the window owns them and hands them to every part that needs them.
    let places = Arc::new(rustam_data::load::Places::from_env());
    let render_stats = Arc::new(RenderStats::default());
    // The start's own pass: `initial` and `attach` of the content share this "now" (the window applies what they asked).
    let mut cx = Cx::new(clock::now());
    let ui_stats = Arc::new(UiStats::default());
    let term_stats = term::Stats::default();
    let mut before: wl::BeforeWindow = Box::new(|_| Ok(Some(Box::new(()) as wl::Guard)));
    let content: Box<dyn app::Content> = if let Some(id) = &options.attach {
        // The node in a window of its own, with its menu and its toasts over it (`ui/attached.rs`).
        let mut attached = ui::Attached::new(Pane::new(id.clone(), options.take, term_stats.clone())?, id, render_stats.clone(), options.script);
        attached.initial(&mut cx);
        Box::new(attached)
    } else if options.demo {
        let mut demo = Demo::new(options.blink, options.blink_on_start, render_stats.clone());
        demo.initial(&mut cx);
        Box::new(demo)
    } else {
        let mut script = options.script;
        let state = if options.sample { None } else { Some(rustam_state::state_path(options.instance.as_deref(), &|name| std::env::var_os(name))?) };
        if let Some(state) = &state {
            // A window that runs already takes this launch's commands and its token now, before anything of a window is
            // made here: a launch that only hands them over (`rustam --select DIR` from a script) reads no state, starts
            // no data load and no import. No window: the start goes on, and the claim of the name in `single_instance`
            // settles who is first. A window that is closing answers only once it has let the name go, which it does after
            // it has written its state (`wl::window::leave`): so the state that `open_state` reads below is the one it left.
            // A window that takes over never forwards: the owner of the name is the window that started it, and waits for this one.
            if !options.take_over {
                let request = Request { commands: options.commands.clone(), activation_token: token.clone() };
                if rustam_instance::send(options.instance.as_deref(), &request)? == Sent::Delivered { return Ok(()); }
            }
            // The first start of the owner's own window takes the old hub's data. An error opens a window of its own that
            // shows it (Retry / Quit) before this window is made; nothing is left half done, the next start repeats the move.
            // (The window it replaces has made the move already.)
            if options.instance.is_none() && !options.take_over {
                match import_phase(&places, state,&token, &render_stats, &options.ui_font, &mut script, options.exit_after, options.no_cursor_shape, options.client_decorations)? {
                    Import::Done(carried) => options.commands.extend(carried),
                    Import::Quit => return Ok(()),
                }
                // A build that was downloaded and never switched to (its window ended without "Restart now") is what this
                // start opens: it goes over to it by the guarded hand-over before it shows a window of its own.
                match takeover::start_waiting(token.clone(), std::mem::take(&mut options.commands)) {
                    Ok(()) => return Ok(()),
                    Err(commands) => options.commands = commands,
                }
            }
        }
        let mut ui = Ui::with_places(places.clone(), Model::sample(), ui_stats.clone(), render_stats.clone(), script);
        ui.freeze_anim = options.freeze_anim;
        // The sessions' questions (`rustam-ctl ask`) are in the state folder beside the window's file; the sample reads them
        // too, so a rig with its own state folder shows them beside its live session.
        ui.set_ask_root(rustam_data::ask::ask_root(&|name| std::env::var_os(name)).ok());
        // The sessions' reports (`rustam-ctl report`), beside the questions.
        ui.set_report_root(rustam_data::report::report_root(&|name| std::env::var_os(name)).ok());
        if let Some(state) = state {
            ui.open_state(state);
            ui.live_data(options.instance.is_none());
            // A window that takes over makes the layout true itself once it is the installed build (`takeover::commit_layout`).
            if options.instance.is_none() && !options.take_over { keep_layout_true() }
            let inbox: ui::Inbox = Rc::new(RefCell::new(Vec::new()));
            ui.set_inbox(inbox.clone());
            // The main window always has its tray icon; a test window (`--instance`) only when asked (`--tray`).
            if options.tray || options.instance.is_none() { ui.want_tray(ui::tray::config(options.instance.as_deref())?); }
            let own = Request { commands: options.commands, activation_token: token };
            before = if options.take_over { queued_instance(options.instance.clone(), own, inbox) } else { single_instance(options.instance.clone(), own, inbox) };
        }
        ui.initial(&mut cx);
        // The window that came back because the build it was asked for did not come up says so.
        if let Some((id, r)) = received.as_ref().and_then(|r| r.failed.as_deref().map(|id| (id, r))) {
            let line = takeover::failed_line(id);
            eprintln!("rustam: {line}");
            ui.toast_start_failed(id, line, r.why.as_deref(), r.unit.as_deref(), &mut cx);
        } else if let Some(from) = received.as_ref().and_then(|r| r.from.as_ref()) {
            // A window that took over says which build it is now.
            ui.toast_long(takeover::arrival_line(from, &rustam_proto::build::Build::own()), &mut cx);
        }
        Box::new(ui)
    };
    let child = received.map(takeover::Child::new);
    let stats = wl::run(content, cx, options.exit_after, before, &options.ui_font, options.no_cursor_shape, options.client_decorations, child)?;
    if options.stats {
        println!("present_bytes={} stale_outside_bytes={} buffers={}", stats.present_bytes, stats.stale_outside_bytes, stats.buffers);
        if options.attach.is_some() {
            term_stats.print();
            return Ok(());
        }
        let (renders, cache_hits) = render_stats.counts();
        let (rebuilds, layouts, marked_area) = ui_stats.counts();
        let [records, gone, bg_changed, bg, tasks, loads] = ui_stats.events();
        println!("cpu_ms={} events: records={records} gone={gone} bg_changed={bg_changed} bg={bg} tasks={tasks} full_loads={loads}", ui::data::cpu_ms().map_or_else(|| "?".to_string(), |v| v.to_string()));
        println!(
            "commits={} frame_signals={} ticks={} timers={} damage_pixels={} tree_rebuilds={} layouts={} marked_area={} player_renders={} cache_hits={}",
            stats.commits, stats.frames, stats.ticks, stats.timers, stats.damage_pixels, rebuilds, layouts, marked_area, renders, cache_hits
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(list: &[&str]) -> Vec<String> { list.iter().map(|s| s.to_string()).collect() }
    #[test]
    fn no_cursor_shape_is_an_opt_in_window_key() {
        let cwd = std::env::temp_dir();
        assert!(!parse(Vec::new(), &cwd).unwrap().unwrap().no_cursor_shape);
        assert!(parse(args(&["--sample", "--no-cursor-shape"]), &cwd).unwrap().unwrap().no_cursor_shape);
    }
    #[test]
    fn client_decorations_is_an_opt_in_window_key() {
        let cwd = std::env::temp_dir();
        assert!(!parse(Vec::new(), &cwd).unwrap().unwrap().client_decorations);
        assert!(parse(args(&["--sample", "--client-decorations"]), &cwd).unwrap().unwrap().client_decorations);
    }
    #[test]
    fn hub_keys_and_window_keys_may_come_in_any_order() {
        let cwd = std::env::temp_dir();
        let options = parse(args(&["--freeze-anim", "--open-resume", "beta", "id1", "--instance", "probe7e", "--exit-after", "2", "--select", "alpha", "--open-new", "gamma", "--script", "new-session;type hi\\n;resume-tab;drop-tab"]), &cwd).unwrap().unwrap();
        assert_eq!(options.commands, vec![Command::OpenResume(cwd.join("beta"), "id1".into()), Command::Select(cwd.join("alpha")), Command::OpenNew(cwd.join("gamma"))]);
        assert_eq!(options.instance.as_deref(), Some("probe7e"));
        assert!(options.freeze_anim && options.exit_after == Some(Duration::from_secs(2)) && options.script.len() == 4);
    }
    #[test]
    fn control_keys_parse_in_any_order_and_make_a_control_launch_unless_another_mode_is_asked() {
        let cwd = std::env::temp_dir();
        let options = parse(args(&["--close-tab", "s1", "--freeze-anim", "--instance", "p1", "--quit"]), &cwd).unwrap().unwrap();
        assert_eq!(options.commands, vec![Command::CloseTab("s1".into()), Command::Quit]);
        assert!(is_control_launch(&options) && options.freeze_anim);
        let options = parse(args(&["--instance", "p1", "--quit"]), &cwd).unwrap().unwrap();
        assert!(is_control_launch(&options));
        assert!(!is_control_launch(&parse(args(&["--select", "a", "--open-new", "b"]), &cwd).unwrap().unwrap()), "hub keys open a window");
        assert!(!is_control_launch(&parse(Vec::new(), &cwd).unwrap().unwrap()));
        for mode in ["--sample", "--demo"] {
            assert!(!is_control_launch(&parse(args(&["--quit", mode]), &cwd).unwrap().unwrap()), "{mode} is its own mode");
        }
        assert!(!is_control_launch(&parse(args(&["--quit", "--attach", "s1"]), &cwd).unwrap().unwrap()));
        assert!(parse(args(&["--close-tab"]), &cwd).is_err(), "--close-tab needs its id");
    }
    #[test]
    fn no_keys_means_no_commands_and_bad_keys_are_errors() {
        let cwd = std::env::temp_dir();
        let options = parse(Vec::new(), &cwd).unwrap().unwrap();
        assert!(options.commands.is_empty() && options.instance.is_none() && options.attach.is_none());
        assert!(parse(args(&["--open-resume", "beta"]), &cwd).is_err());
        assert!(parse(args(&["--instance", "bad-name"]), &cwd).is_err());
        assert!(parse(args(&["--take"]), &cwd).is_err());
        assert!(parse(args(&["--select"]), &cwd).is_err(), "a key without its value is still an error");
        let attach = parse(args(&["--attach", "s1", "--take", "--instance", "x"]), &cwd).unwrap().unwrap();
        assert_eq!((attach.attach.as_deref(), attach.take, attach.instance.as_deref()), (Some("s1"), true, Some("x")));
    }
    #[test]
    fn version_keys_are_found_anywhere_and_unknown_keys_are_passed_over() {
        assert!(wants_version(&args(&["--version"])) && wants_version(&args(&["--select", "a", "-V"])));
        assert!(!wants_version(&args(&["--select", "a"])) && !wants_version(&args(&["-v"])));
        assert_eq!(version(), rustam_proto::build::Build::own().line("rustam"));
        assert!(version().starts_with(&format!("rustam {}", env!("CARGO_PKG_VERSION"))));
        let cwd = std::env::temp_dir();
        let options = parse(args(&["--wat", "--select", "rustam-no-such-folder-u-k1", "-x", "--sample"]), &cwd).unwrap().unwrap();
        assert!(options.sample && options.commands == vec![Command::Select(cwd.join("rustam-no-such-folder-u-k1"))]);
        assert!(parse(args(&["--wat", "--select"]), &cwd).is_err(), "--select without its value is an error");
    }
    #[test]
    fn the_interface_font_is_dejavu_unless_the_key_names_another() {
        let cwd = std::env::temp_dir();
        assert_eq!(parse(Vec::new(), &cwd).unwrap().unwrap().ui_font, fonts::UiFont::Default);
        assert_eq!(parse(args(&["--ui-font", "desktop"]), &cwd).unwrap().unwrap().ui_font, fonts::UiFont::Desktop);
        assert_eq!(parse(args(&["--ui-font", "Noto Sans", "--sample"]), &cwd).unwrap().unwrap().ui_font, fonts::UiFont::Named("Noto Sans".into()));
        assert!(parse(args(&["--ui-font"]), &cwd).is_err() && parse(args(&["--ui-font", " "]), &cwd).is_err());
    }
    #[test]
    fn take_over_is_a_window_key_of_its_own_and_takes_no_other_mode() {
        let cwd = std::env::temp_dir();
        assert!(!parse(Vec::new(), &cwd).unwrap().unwrap().take_over);
        assert!(parse(args(&["--take-over"]), &cwd).unwrap().unwrap().take_over);
        let with = parse(args(&["--freeze-anim", "--take-over", "--instance", "x", "--select", "a"]), &cwd).unwrap().unwrap();
        assert!(with.take_over && with.freeze_anim && with.instance.as_deref() == Some("x") && with.commands == vec![Command::Select(cwd.join("a"))]);
        assert!(wants_take_over(&args(&["--freeze-anim", "--take-over"])) && !wants_take_over(&args(&["--take"])));
        for other in [["--attach", "s1"], ["--quit", "--tray"], ["--close-tab", "s1"]] {
            let mut list = vec!["--take-over"];
            list.extend(other);
            assert!(parse(args(&list), &cwd).is_err(), "{list:?}");
        }
        assert!(parse(args(&["--take-over", "--sample"]), &cwd).is_err() && parse(args(&["--take-over", "--demo"]), &cwd).is_err());
    }
    #[test]
    fn help_names_take_over_in_one_line_and_not_in_the_usage() {
        let help = help_text();
        let lines: Vec<&str> = help.lines().filter(|line| line.contains("--take-over")).collect();
        assert_eq!(lines, ["  --take-over        (used by rustam itself)"]);
        assert!(help.contains("--no-cursor-shape  Do not use wp_cursor_shape_v1") && help.starts_with("rustam — Wayland window\n\nUsage: rustam [--attach ID"));
    }
    #[test]
    fn the_tray_is_off_unless_the_key_is_given() {
        let cwd = std::env::temp_dir();
        assert!(!parse(Vec::new(), &cwd).unwrap().unwrap().tray);
        assert!(parse(args(&["--tray", "--instance", "x"]), &cwd).unwrap().unwrap().tray);
    }
}
