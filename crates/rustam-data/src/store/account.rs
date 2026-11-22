use std::fs;

pub struct Account { pub name: String, pub email: String, pub plan: String }

pub fn read() -> Option<Account> {
    let path = super::claude_dir().with_file_name(".claude.json");
    parse(&fs::read(path).ok()?)
}

fn parse(bytes: &[u8]) -> Option<Account> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let account = value.get("oauthAccount")?;
    let field = |key| account.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let email: String = field("emailAddress");
    let name = account.get("displayName").and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty()).map(str::to_owned)
        .or_else(|| email.split_once('@').map(|(local, _)| local.to_owned()).filter(|name| !name.is_empty()))?;
    Some(Account { name, email, plan: field("planDisplayName") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_account() {
        let account = parse(br#"{"oauthAccount":{"displayName":"Ada","emailAddress":"ada@example.com","planDisplayName":"Pro"}}"#).unwrap();
        assert_eq!((account.name.as_str(), account.email.as_str(), account.plan.as_str()), ("Ada", "ada@example.com", "Pro"));
    }

    #[test]
    fn email_fallback() {
        let account = parse(br#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#).unwrap();
        assert_eq!((account.name.as_str(), account.plan.as_str()), ("ada", ""));
    }

    #[test]
    fn missing_account() { assert!(parse(br#"{}"#).is_none()); }

    #[test]
    fn invalid_json() { assert!(parse(b"not JSON").is_none()); }
}
