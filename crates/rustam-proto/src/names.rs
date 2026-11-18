use std::path::{Path, PathBuf};

pub const SESSION_UNIT_GLOB: &str = "rustam-s-*.service";
pub const CLAUDE_DAEMON_UNIT: &str = "rustam-claude-daemon.service";
pub const SESSION_ENV: &str = "RUSTAM_SESSION";
pub const PROJECT_ENV: &str = "RUSTAM_PROJECT";
pub const PROTO_ENV: &str = "RUSTAM_PROTO";

pub fn valid_id(id: &str) -> bool {
    id.len() == 12
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub fn session_unit(id: &str) -> Option<String> {
    valid_id(id).then(|| format!("rustam-s-{id}.service"))
}

pub fn id_from_session_unit(name: &str) -> Option<&str> {
    let id = name.strip_prefix("rustam-s-")?.strip_suffix(".service")?;
    valid_id(id).then_some(id)
}

pub fn runtime_directory(id: &str) -> Option<String> {
    valid_id(id).then(|| format!("rustam/s/{id}"))
}

pub fn socket_path(runtime_dir: &Path, id: &str) -> Option<PathBuf> {
    Some(runtime_dir.join(runtime_directory(id)?).join("sock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unit_and_socket() {
        let id = "abc123def456";
        assert_eq!(id_from_session_unit(&session_unit(id).unwrap()), Some(id));
        assert_eq!(session_unit("bad"), None);
        assert_eq!(id_from_session_unit("rustam-s-ABC123def456.service"), None);
        assert_eq!(
            socket_path(Path::new("/run/user/1000"), id).unwrap(),
            PathBuf::from("/run/user/1000/rustam/s/abc123def456/sock")
        );
    }
}
