//! Single-instance transport for the rustam window.

use std::path::{Path, PathBuf};

use calloop::{LoopHandle, RegistrationToken, channel};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    fdo::{RequestNameFlags, RequestNameReply},
};

const BASE_NAME: &str = "dev.rustam.Hub";
const OBJECT_PATH: &str = "/dev/rustam/Hub";
const INTERFACE: &str = "dev.rustam.Hub1";

type WireCommand = (String, String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Select(PathBuf),
    OpenNew(PathBuf),
    OpenResume(PathBuf, String),
}

impl Command {
    fn to_wire(&self) -> Result<WireCommand, String> {
        let (kind, path, id) = match self {
            Self::Select(path) => ("select", path, ""),
            Self::OpenNew(path) => ("open-new", path, ""),
            Self::OpenResume(path, id) => ("open-resume", path, id.as_str()),
        };
        let path = path
            .to_str()
            .ok_or_else(|| "D-Bus cannot carry a non-UTF-8 path".to_owned())?;
        Ok((kind.to_owned(), path.to_owned(), id.to_owned()))
    }

    fn from_wire((kind, path, id): WireCommand) -> Result<Self, String> {
        match kind.as_str() {
            "select" if id.is_empty() => Ok(Self::Select(path.into())),
            "open-new" if id.is_empty() => Ok(Self::OpenNew(path.into())),
            "open-resume" => Ok(Self::OpenResume(path.into(), id)),
            _ => Err(format!("invalid command kind or id: {kind}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub commands: Vec<Command>,
    pub instance: Option<String>,
    pub rest: Vec<String>,
}

/// Parses only rustam's own options, preserving other arguments in `rest`.
pub fn parse_cli(args: impl IntoIterator<Item = String>, cwd: &Path) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let mut cli = Cli { commands: Vec::new(), instance: None, rest: Vec::new() };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--select" | "--open-new" => {
                let value = option_value(&mut args, &arg)?;
                let path = resolve(cwd, &value);
                let command = if arg == "--select" {
                    Command::Select(path.canonicalize().unwrap_or(path))
                } else {
                    Command::OpenNew(path)
                };
                cli.commands.push(command);
            }
            "--open-resume" => {
                let path = resolve(cwd, &option_value(&mut args, &arg)?);
                let id = option_value(&mut args, &arg)?;
                cli.commands.push(Command::OpenResume(path, id));
            }
            "--instance" => {
                let suffix = option_value(&mut args, &arg)?;
                bus_name(Some(&suffix))?;
                cli.instance = Some(suffix);
            }
            _ => cli.rest.push(arg),
        }
    }
    Ok(cli)
}

fn option_value(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String, String> {
    match args.next() {
        Some(value) if !value.is_empty() && !value.starts_with("--") => Ok(value),
        Some(value) if value.starts_with("--") => Err(format!("{option} requires a value before {value}")),
        _ => Err(format!("{option} requires a value")),
    }
}

fn resolve(cwd: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() { path.to_owned() } else { cwd.join(path) }
}

pub fn bus_name(instance: Option<&str>) -> Result<String, String> {
    match instance {
        None => Ok(BASE_NAME.to_owned()),
        Some(suffix) if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
            Ok(format!("{BASE_NAME}.{suffix}"))
        }
        Some(_) => Err("instance suffix must match [A-Za-z0-9_]+".to_owned()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub commands: Vec<Command>,
    pub activation_token: Option<String>,
}

pub enum Claim<'l, D> {
    First(Instance<'l, D>),
    Forwarded,
}

struct Hub { sender: channel::Sender<Request> }

#[zbus::interface(name = "dev.rustam.Hub1")]
impl Hub {
    fn run(&self, commands: Vec<WireCommand>, activation_token: String) -> zbus::fdo::Result<()> {
        let commands = commands.into_iter().map(Command::from_wire)
            .collect::<Result<Vec<_>, _>>()
            .map_err(zbus::fdo::Error::InvalidArgs)?;
        let activation_token = if activation_token.is_empty() { None } else { Some(activation_token) };
        self.sender.send(Request { commands, activation_token })
            .map_err(|_| zbus::fdo::Error::Failed("window event loop is unavailable".to_owned()))
    }
}

/// Claims the bus name, or forwards `own` to its current owner.
pub fn claim<'l, D: 'l>(
    handle: &LoopHandle<'l, D>,
    instance: Option<&str>,
    own: Request,
    on_request: impl FnMut(Request) + 'l,
) -> Result<Claim<'l, D>, String> {
    let name = bus_name(instance)?;
    let (sender, receiver) = channel::channel();
    let connection = Builder::session()
        .map_err(|e| e.to_string())?
        .serve_at(OBJECT_PATH, Hub { sender: sender.clone() })
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
    match connection.request_name_with_flags(name.as_str(), RequestNameFlags::DoNotQueue.into()) {
        Ok(RequestNameReply::PrimaryOwner) => {
            let mut on_request = on_request;
            let token = handle.insert_source(receiver, move |event, _, _| {
                if let channel::Event::Msg(request) = event { on_request(request); }
            }).map_err(|e| e.to_string())?;
            if sender.send(own).is_err() {
                handle.remove(token);
                return Err("window event loop is unavailable".to_owned());
            }
            Ok(Claim::First(Instance { connection, handle: handle.clone(), token }))
        }
        // With `DoNotQueue`, zbus reports an already-owned name as `NameTaken`.
        Err(zbus::Error::NameTaken) | Ok(RequestNameReply::Exists) => {
            let commands = own.commands.iter().map(Command::to_wire).collect::<Result<Vec<_>, _>>()?;
            let proxy = Proxy::new(&connection, name.as_str(), OBJECT_PATH, INTERFACE)
                .map_err(|e| e.to_string())?;
            proxy.call::<_, _, ()>("Run", &(commands, own.activation_token.unwrap_or_default()))
                .map_err(|e| e.to_string())?;
            Ok(Claim::Forwarded)
        }
        Ok(reply) => Err(format!("unexpected D-Bus name claim reply: {reply}")),
        Err(e) => Err(e.to_string()),
    }
}

/// Keeps the bus connection and calloop source alive for the first instance.
pub struct Instance<'l, D> {
    connection: Connection,
    handle: LoopHandle<'l, D>,
    token: RegistrationToken,
}

impl<D> Drop for Instance<'_, D> {
    fn drop(&mut self) {
        self.handle.remove(self.token);
        let _ = &self.connection;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_commands_and_preserves_unknown_arguments() {
        let cwd = std::env::temp_dir();
        let args = ["--other", "one", "--open-new", "alpha", "--open-resume", "beta", "id1",
            "--select", "missing", "--open-resume", "gamma", "id2", "--instance", "preview_2", "-x"];
        let cli = parse_cli(args.into_iter().map(str::to_owned), &cwd).unwrap();
        assert_eq!(cli.commands, vec![
            Command::OpenNew(cwd.join("alpha")),
            Command::OpenResume(cwd.join("beta"), "id1".into()),
            Command::Select(cwd.join("missing")),
            Command::OpenResume(cwd.join("gamma"), "id2".into()),
        ]);
        assert_eq!(cli.instance.as_deref(), Some("preview_2"));
        assert_eq!(cli.rest, ["--other", "one", "-x"]);
    }

    #[test]
    fn select_canonicalizes_existing_path() {
        let cli = parse_cli(["--select".into(), "..".into()], Path::new("/tmp")).unwrap();
        assert_eq!(cli.commands, vec![Command::Select(PathBuf::from("/"))]);
    }

    #[test]
    fn missing_values_are_errors() {
        for args in [vec!["--select"], vec!["--open-new"], vec!["--open-resume", "folder"],
            vec!["--instance"], vec!["--select", "--open-new", "folder"]] {
            assert!(parse_cli(args.into_iter().map(str::to_owned), Path::new("/tmp")).is_err());
        }
    }

    #[test]
    fn bus_names_and_invalid_suffix() {
        assert_eq!(bus_name(None).as_deref(), Ok("dev.rustam.Hub"));
        assert_eq!(bus_name(Some("test_42")).as_deref(), Ok("dev.rustam.Hub.test_42"));
        for bad in ["", "bad-name", "x.y", "é"] {
            assert!(bus_name(Some(bad)).is_err());
        }
    }

    #[test]
    fn command_wire_round_trip() {
        for command in [Command::Select("/a".into()), Command::OpenNew("/b".into()),
            Command::OpenResume("/c".into(), "session".into())] {
            assert_eq!(Command::from_wire(command.to_wire().unwrap()).unwrap(), command);
        }
        assert_eq!(Command::Select("/a".into()).to_wire().unwrap(), ("select".into(), "/a".into(), "".into()));
        assert_eq!(Command::OpenNew("/b".into()).to_wire().unwrap(), ("open-new".into(), "/b".into(), "".into()));
        assert_eq!(Command::OpenResume("/c".into(), "id".into()).to_wire().unwrap(),
            ("open-resume".into(), "/c".into(), "id".into()));
        assert!(Command::from_wire(("unknown".into(), "/a".into(), "".into())).is_err());
    }
}
