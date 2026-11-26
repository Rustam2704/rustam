use std::path::PathBuf;

pub struct ClaudeLaunch<'a> {
    pub name: &'a str,
    pub plugin_dirs: &'a [PathBuf],
    pub fullscreen: bool,
    pub resume: Option<&'a str>,
    /// With `resume`: a new conversation that continues the old one (`--fork-session`), so it gets its own name.
    pub fork: bool,
    /// With `resume` (not a fork): the hub keeps its own name for the conversation ("Rename…" while it was closed, or
    /// the old hub's name), so `name` goes as `--name` and becomes Claude Code's name too.
    pub rename: bool,
    /// With `resume`: the first message of the resumed conversation. It stands after `--`, so claude never reads it as
    /// an option (a message that began with "-" was "unknown option"). Without `resume` it is not used.
    pub prompt: Option<&'a str>,
}

/// The inherited CLAUDE* removal belongs to the launch's reading of its environment (`names::claude_env`).
pub fn claude_command(input: ClaudeLaunch<'_>) -> (Vec<String>, Vec<(String, String)>) {
    let mut argv = vec!["claude".to_string()];
    argv.extend(
        input
            .plugin_dirs
            .iter()
            .map(|dir| format!("--plugin-dir={}", dir.display())),
    );
    // `--name` on a resume renames the conversation (seen live 18.11 — the owner's conversation was retitled to the
    // folder's next launch name). So a resumed conversation gets it only when the name is the hub's own name of it
    // (`rename`); without one it keeps the name Claude Code has.
    match input.resume {
        Some(id) if input.fork => argv.extend(["--resume".into(), id.into(), "--fork-session".into(), format!("--name={}", input.name)]),
        Some(id) if input.rename => argv.extend(["--resume".into(), id.into(), format!("--name={}", input.name)]),
        Some(id) => argv.extend(["--resume".into(), id.into()]),
        None => argv.push(format!("--name={}", input.name)),
    }
    if let (Some(_), Some(prompt)) = (input.resume, input.prompt) { argv.extend(["--".into(), prompt.into()]); }
    let env = if input.fullscreen {
        vec![]
    } else {
        vec![("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN".into(), "1".into())]
    };
    (argv, env)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_modes() {
        let dirs = [PathBuf::from("/plugin/a"), PathBuf::from("/plugin/b")];
        let (argv, env) = claude_command(ClaudeLaunch {
            name: "hello",
            plugin_dirs: &dirs,
            fullscreen: false,
            resume: Some("old"),
            fork: false,
            rename: false,
            prompt: None,
        });
        assert_eq!(
            argv,
            [
                "claude",
                "--plugin-dir=/plugin/a",
                "--plugin-dir=/plugin/b",
                "--resume",
                "old"
            ]
        );
        assert_eq!(
            env,
            [("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN".into(), "1".into())]
        );
        let (argv, env) = claude_command(ClaudeLaunch {
            name: "hello",
            plugin_dirs: &dirs,
            fullscreen: true,
            resume: None,
            fork: false,
            rename: false,
            prompt: None,
        });
        assert_eq!(argv.len(), 4);
        assert!(env.is_empty());
        // A fork is a new conversation: it carries the launch name.
        let (argv, _) = claude_command(ClaudeLaunch { name: "p-r3", plugin_dirs: &[], fullscreen: true, resume: Some("old"), fork: true, rename: false, prompt: None });
        assert_eq!(argv, ["claude", "--resume", "old", "--fork-session", "--name=p-r3"]);
    }
    fn with_prompt(resume: Option<&str>, prompt: Option<&str>) -> Vec<String> {
        claude_command(ClaudeLaunch { name: "p-r4", plugin_dirs: &[], fullscreen: true, resume, fork: false, rename: false, prompt }).0
    }
    #[test]
    fn a_resume_with_a_first_message_puts_it_after_the_double_dash_and_has_no_name() {
        assert_eq!(with_prompt(Some("old"), Some("hello there")), ["claude", "--resume", "old", "--", "hello there"]);
        // A text that begins with "-" stays one argument after `--`.
        assert_eq!(with_prompt(Some("old"), Some("-v and more")), ["claude", "--resume", "old", "--", "-v and more"]);
        // Without `resume` the message is not used: a new session is started by its name only.
        assert_eq!(with_prompt(None, Some("hello")), ["claude", "--name=p-r4"]);
    }
    #[test]
    fn a_resume_takes_the_hub_name_only_when_the_hub_has_one() {
        let resume = |rename| claude_command(ClaudeLaunch { name: "renamed", plugin_dirs: &[], fullscreen: true, resume: Some("old"), fork: false, rename, prompt: Some("go") }).0;
        assert_eq!(resume(true), ["claude", "--resume", "old", "--name=renamed", "--", "go"]);
        assert_eq!(resume(false), ["claude", "--resume", "old", "--", "go"]);
    }
}
