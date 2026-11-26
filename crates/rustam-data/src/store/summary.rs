use crate::sys::proc;
use std::{io, path::Path, process::Command, time::Duration};

/// The old hub's prompt: the default of `prompt_summary` of config.toml (the window's settings, "Prompts"). A summary
/// run is known by how `run` starts it, not by this text (`index::parse_session`).
pub const PROMPT: &str = "In at most 3 sentences and 60 words, say what this project is, its current state and where the resume point is. Use README.md, CLAUDE.md, RESUME.md, NEXT.md and the newest work/*/RESUME.md if present (work/*/RESUME.md is the usual resume point). Plain text, no markdown, no preamble.";

fn run(binary: &str, prompt: &str, path: &Path, model: bool) -> Result<String, String> {
    let mut command = Command::new(binary);
    command.current_dir(path).args(["-p", "--output-format", "text", "--no-session-persistence"]);
    if model { command.args(["--model", "haiku"]); }
    command.arg(prompt);
    let done = proc::run_bounded(command, None, Duration::from_secs(120), 1024 * 1024)
        .map_err(|e| if e.kind() == io::ErrorKind::TimedOut { "Claude timed out".to_owned() } else { e.to_string() })?;
    let output = String::from_utf8_lossy(&done.stdout).trim().to_string();
    if done.status.success() && !output.is_empty() { return Ok(output); }
    Err(String::from_utf8_lossy(&done.stderr).lines().next().filter(|s| !s.is_empty()).unwrap_or("Claude returned no summary").into())
}

/// `binary`: the claude the hub runs everywhere else (`claude_bin` of config.toml); `prompt`: what it is asked
/// (`prompt_summary` of config.toml).
pub fn generate(binary: &str, prompt: &str, path: &Path) -> Result<String, String> {
    match run(binary, prompt, path, true) {
        Err(error) if error.contains("--model") || error.to_lowercase().contains("model") => run(binary, prompt, path, false),
        other => other,
    }
}
