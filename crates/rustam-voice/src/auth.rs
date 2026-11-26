//! What the connection needs from Claude Code's own files: the sign-in token, the language setting, the version.
//! The token file is only read (Claude Code renews it), on every dictation, and the token is never printed.

use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const EXPIRED: &str =
    "Claude sign-in has expired: send a message in any Claude Code session (it renews the sign-in), then hold Space again";
pub(crate) const NOT_FOUND: &str = "Claude sign-in not found: run /login in Claude Code";

/// The version sent in `User-Agent` when the installed one cannot be read.
const FALLBACK_VERSION: &str = "2.1.322";

/// The OAuth access token. Its `Debug` hides the value.
pub(crate) struct Token(String);

impl Token {
    pub(crate) fn bearer(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// Reads `claudeAiOauth.accessToken` and `claudeAiOauth.expiresAt` (ms since the epoch) from the credentials file.
pub(crate) fn read_token(credentials: &Path) -> Result<Token, &'static str> {
    let bytes = std::fs::read(credentials).map_err(|_| NOT_FOUND)?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| NOT_FOUND)?;
    let oauth = &json["claudeAiOauth"];
    let token = oauth["accessToken"].as_str().filter(|t| !t.is_empty()).ok_or(NOT_FOUND)?;
    if let Some(expires) = oauth["expiresAt"].as_f64() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
        if expires <= now {
            return Err(EXPIRED);
        }
    }
    Ok(Token(token.to_string()))
}

/// The `language` field of Claude Code's settings file, or the message locale when it is not set, as a service code.
pub(crate) fn language(settings: &Path, locale: Option<&str>) -> &'static str {
    let value: Option<serde_json::Value> =
        std::fs::read(settings).ok().and_then(|b| serde_json::from_slice(&b).ok());
    crate::lang::dictation_language(value.as_ref().and_then(|v| v["language"].as_str()), locale)
}

fn looks_like_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The installed Claude Code version: the name of the file the launcher link finally points to.
pub(crate) fn version(claude: &Path) -> String {
    std::fs::canonicalize(claude)
        .ok()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
        .filter(|n| looks_like_version(n))
        .unwrap_or_else(|| FALLBACK_VERSION.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_table() {
        for (name, ok) in [("2.1.322", true), ("10.0", true), ("2.1", true), ("claude", false), ("2..1", false), ("2.1.x", false)] {
            assert_eq!(looks_like_version(name), ok, "{name}");
        }
        assert_eq!(version(Path::new("/nonexistent/claude")), FALLBACK_VERSION);
    }

    #[test]
    fn token_debug_hides_value() {
        let t = Token("sk-ant-secret-value".into());
        assert!(!format!("{t:?}").contains("secret"));
    }
}
