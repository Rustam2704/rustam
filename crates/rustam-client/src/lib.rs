//! Shared session launch, discovery, and socket clients.
pub mod blocking;
pub mod budget;
pub mod conn;
pub mod focus;
pub mod journal;
pub mod launch;
pub mod memory;
pub mod plugin;
pub mod portal;
pub mod sessions;
pub mod units;
pub mod window_unit;
#[cfg(test)]
mod testbus;

pub type SessionId = String;

pub(crate) fn sibling_binary(name: &str) -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut dir = exe.parent().ok_or("executable has no parent")?;
    if dir.file_name().is_some_and(|n| n == "examples" || n == "deps") {
        dir = dir.parent().ok_or("executable has no parent")?;
    }
    Ok(dir.join(name))
}
