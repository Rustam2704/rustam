use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;
use crate::sys::proc;
use std::{fs, io, path::{Path, PathBuf}, process::Command, time::Duration};

#[derive(Clone, Debug)]
pub struct Pool {
    pub name: String,
    /// Compact row label for the usage popover ("5h", "Week", "Fable" for a per-model weekly limit, "Gemini 5h", "Claude+GPT Week"; always "Week", never "wk"); Flow: the credits value.
    pub short: String,
    pub used_percent: Option<f64>,
    pub detail: String,
    /// When the window resets; the popover shows HH:MM within 24 h, otherwise the weekday.
    pub resets_at: Option<DateTime<Local>>,
    /// For a limit of one model inside Claude's week (Fable): how much of the WEEK limit this model's use is, in
    /// percent of the week limit. `used_percent` of the same pool is the use of the model's own limit.
    pub week_share: Option<f64>,
}
/// The name of the pool of Claude's week limit for all models: the gauge in the header shows this pool.
pub const CLAUDE_WEEK: &str = "Claude — week (all models)";

fn reset_at(value: &Value) -> Option<DateTime<Local>> {
    value.as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Local))
        .or_else(|| value.as_i64().and_then(|n| Local.timestamp_opt(n, 0).single()))
}
fn reset_time(value: &Value) -> String { reset_at(value).map(reset_words).unwrap_or_default() }
fn reset_words(at: DateTime<Local>) -> String { format!("resets {}", at.format("%a %H:%M")) }
/// Reset column text: `HH:MM` when the reset is less than 24 h away (or already past), else the weekday (`Thu`).
pub fn reset_label(at: DateTime<Local>, now: DateTime<Local>) -> String {
    if at - now < chrono::Duration::hours(24) { at.format("%H:%M").to_string() } else { at.format("%a").to_string() }
}
/// The first moment after `now` at which `reset_label(at, _)` reads otherwise: the weekday turns into `HH:MM` the first
/// instant the reset is less than 24 h away; after that the label never changes (a past reset stays `HH:MM`, as in the
/// old hub). `None`: it already reads `HH:MM`.
pub fn reset_label_changes(at: DateTime<Local>, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let turn = at - chrono::Duration::hours(24);
    (now <= turn).then(|| turn + chrono::Duration::nanoseconds(1))
}
fn percent(value: &Value) -> Option<f64> { value.as_f64().filter(|n| n.is_finite()) }
fn pool(name: impl Into<String>, short: impl Into<String>, used_percent: Option<f64>, detail: String, resets_at: Option<DateTime<Local>>) -> Pool {
    Pool { name: name.into(), short: short.into(), used_percent, detail, resets_at, week_share: None }
}
fn trim_label(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max { text.to_owned() } else { text.chars().take(max - 1).collect::<String>() + "…" }
}

pub fn parse_claude(bytes: &[u8]) -> Result<Vec<Pool>, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if v.get("error").is_some() { return Err("Claude usage response: error".into()); }
    let mut out = Vec::new();
    // `five_hour` is null since the 5-hour limit went (seen 16.11.2026); an account that still has one gets its row
    for (key, name, short) in [("five_hour", "Claude — 5 hours", "5h"), ("seven_day", CLAUDE_WEEK, "Week")] {
        if let Some(w) = v.get(key).filter(|x| x.is_object()) {
            out.push(pool(name, short, percent(&w["utilization"]), reset_time(&w["resets_at"]), reset_at(&w["resets_at"])));
        }
    }
    if let Some(limits) = v["limits"].as_array() {
        for (index, w) in limits.iter().enumerate() {
            if w["kind"].as_str() != Some("weekly_scoped") { continue; }
            let model = w["scope"]["model"]["display_name"].as_str().unwrap_or("model");
            let mut scoped = pool(format!("Claude — {model} week"), trim_label(model, 14), percent(&w["percent"]), reset_time(&w["resets_at"]), reset_at(&w["resets_at"]));
            // `weekly_scoped_shares` says how much of the week limit this model's use is (and may be at most:
            // `allowance_percent_of_weekly`, 50 for Fable on 16.11.2026); it names the limit by its place in `limits`
            scoped.week_share = v["weekly_scoped_shares"].as_array().into_iter().flatten()
                .find(|share| share["limit_index"].as_u64() == Some(index as u64))
                .and_then(|share| percent(&share["used_percent_of_weekly"]));
            out.push(scoped);
        }
    }
    if out.is_empty() { Err("Claude usage windows missing".into()) } else { Ok(out) }
}

/// The newest rate-limit event of a Codex session file, as of `now`: a window whose reset time has passed since that
/// event has had no use (a use would have written a newer event) and is shown empty, not with the old percent.
pub fn parse_codex(bytes: &[u8], now: DateTime<Local>) -> Result<Vec<Pool>, String> {
    for line in bytes.split(|b| *b == b'\n').rev() {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue; };
        let limits = &v["payload"]["rate_limits"];
        if !limits.is_object() { continue; }
        let mut out = Vec::new();
        for (key, default, default_short) in [("primary", "5 hours", "5h"), ("secondary", "week", "Week")] {
            let w = &limits[key];
            if !w.is_object() { continue; }
            let (title, short) = match w["window_minutes"].as_i64() {
                Some(300) => ("5 hours".to_owned(), "5h".to_owned()), Some(10080) => ("week".to_owned(), "Week".to_owned()),
                Some(n) => (format!("{n} minutes"), format!("{n}m")), None => (default.to_owned(), default_short.to_owned()),
            };
            let (used, resets) = (percent(&w["used_percent"]), reset_at(&w["resets_at"]));
            if used.is_some() && resets.is_some_and(|at| at <= now) {
                out.push(pool(format!("Codex — {title}"), short, Some(0.0), "not used since the window reset".to_owned(), None));
            } else {
                out.push(pool(format!("Codex — {title}"), short, used, reset_time(&w["resets_at"]), resets));
            }
        }
        if !out.is_empty() { return Ok(out); }
    }
    Err("Codex rate limits missing".into())
}

/// The rows of `agy -p /usage --output-format json`, read at `now` (RU-105: the groups and buckets of the answer's
/// `command.data`, not the text table it prints for a person). The shape, of 26.11.2026:
/// `{"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"name":"Weekly Limit Remaining",
/// "window":"weekly","remaining_fraction":1,"reset_time":"…Z"}, …]}, …]}}}`. agy leaves out a field whose value is
/// zero or empty (its `omitempty`): a bucket without `remaining_fraction` has nothing left, one without that and without
/// `reset_time` too is the one its text table calls "disabled".
pub fn parse_agy(bytes: &[u8], account: &str, now: DateTime<Local>) -> Result<Vec<Pool>, String> {
    let answer: Value = serde_json::from_slice(bytes).map_err(|e| format!("Antigravity usage is no JSON: {e}"))?;
    let groups = answer.pointer("/command/data/groups").and_then(Value::as_array).ok_or("Antigravity usage groups missing")?;
    // (group index, 0 = 5h / 1 = week / 2 = other, pool): the popover wants 5h first, then the week row, per group.
    let mut rows: Vec<(usize, u8, Pool)> = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        let bucket = group.get("name").and_then(Value::as_str).unwrap_or_default().trim();
        for item in group.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            let (rank, pool) = agy_row(bucket, item, account, now);
            rows.push((index, rank, pool));
        }
    }
    rows.sort_by_key(|(index, rank, _)| (*index, *rank));
    let out: Vec<Pool> = rows.into_iter().map(|(_, _, p)| p).collect();
    if out.is_empty() { Err("Antigravity usage rows missing".into()) } else { Ok(out) }
}
/// One bucket `item` of the group `bucket` of `parse_agy`: its place in the group (0 = 5h, 1 = week, 2 = other) and
/// its pool.
fn agy_row(bucket: &str, item: &Value, account: &str, now: DateTime<Local>) -> (u8, Pool) {
    let label = item.get("name").and_then(Value::as_str).unwrap_or_default().trim();
    let fraction = item.get("remaining_fraction").and_then(percent);
    let reset = item.get("reset_time").filter(|v| v.as_str().is_some_and(|s| !s.is_empty()));
    let disabled = fraction.is_none() && reset.is_none();
    let left = (!disabled).then(|| fraction.unwrap_or(0.0) * 100.0);
    // a number is what is LEFT only where the bucket says so ("… Limit Remaining"); "Gemini 4 Argon Weekly Limit 0%"
    // (16.11.2026) does not say whether it is used or left, and is shown as given, without a bar
    let says_remaining = label.contains("Remaining");
    let remaining = left.filter(|_| says_remaining);
    // A reset time that is not ahead of the reading is none: agy gives 1970-01-01, the unset time, for a window it has
    // no time for (the main account's "Claude and GPT models", 25.11 and 26.11.2026), and it read as "02:00".
    let resets = reset.and_then(reset_at).filter(|at| *at > now);
    // Nothing used: no window runs and there is no reset to wait for. agy then gives the time of the reading plus the
    // window, which moves on with every reading (both accounts, 16.11, 25.11 and 26.11.2026).
    let unused = remaining == Some(100.0);
    let resets = resets.filter(|_| !unused);
    let detail = if disabled { "disabled".to_owned() }
        else if !says_remaining { format!("{}% (agy does not say: used or left)", left.unwrap_or(0.0).round()) }
        else if unused { "not used since the window reset".to_owned() }
        else { resets.map_or_else(|| "agy gives no reset time".to_owned(), reset_words) };
    let window = label.trim_end_matches(" Remaining");
    // "Gemini Models" is the bucket of the ordinary Gemini models; a bucket of one model ("Gemini 4 Argon") is named by
    // the model, or the two would both read "Gemini Week"
    let bucket_short = if bucket == "Gemini Models" { "Gemini".to_owned() }
        else if let Some(model) = bucket.strip_prefix("Gemini ") { trim_label(model.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' '), 14) }
        else if bucket.starts_with("Claude and GPT") { "Claude+GPT".to_owned() }
        else { trim_label(bucket, 14) };
    // The window as agy names it ("5h", "weekly"); a bucket without it by its name, as the text table was read.
    let (window_short, rank) = match item.get("window").and_then(Value::as_str) {
        Some("5h") => ("5h", 0),
        Some("weekly") => ("Week", 1),
        _ if window.contains("Five Hour") => ("5h", 0),
        _ if window.contains("Week") => ("Week", 1),
        _ => ("", 2),
    };
    let short = if window_short.is_empty() { trim_label(&format!("{bucket_short} {window}"), 14) } else { format!("{bucket_short} {window_short}") };
    let name = format!("Antigravity {account} — {bucket} · {window}");
    (rank, pool(name, short, remaining.map(|n| 100.0 - n), detail, resets))
}

pub fn parse_flow(bytes: &[u8], account: &str) -> Result<Vec<Pool>, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if v["status"] != "ok" { return Err(v["error"]["title"].as_str().or_else(|| v["error"].as_str()).unwrap_or("Flow credits unavailable").to_owned()); }
    let credits = v["credits"].as_f64().ok_or("Flow credits missing")?;
    Ok(vec![pool(format!("Flow {account} — credits"), format_credits(credits), None, format!("{credits} remaining"), None)])
}

/// "1 240 cr" (thin groups of three, no decimals unless the value has them).
fn format_credits(credits: f64) -> String {
    let digits = format!("{}", credits.round() as i64);
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 && c != '-' && digits.as_bytes()[i - 1] != b'-' { out.push('\u{202f}'); }
        out.push(c);
    }
    format!("{out} cr")
}

/// The most a usage source may print (they answer with a screen of text or a small JSON).
const SOURCE_OUTPUT_CAP: usize = 1024 * 1024;

fn command(cmd: Command, limit: Duration) -> Result<Vec<u8>, String> {
    let done = proc::run_bounded(cmd, None, limit, SOURCE_OUTPUT_CAP).map_err(|e| {
        if e.kind() != io::ErrorKind::TimedOut { return e.to_string(); }
        // a source that waits for a sign-in says so and then waits (agy: "Authentication required…", 60 s)
        let said = e.get_ref().and_then(|inner| inner.downcast_ref::<proc::Unfinished>())
            .map(|u| [u.stdout.as_slice(), u.stderr.as_slice()].concat()).unwrap_or_default();
        if String::from_utf8_lossy(&said).contains("Authentication required") { return "not signed in — sign this account in again".to_owned(); }
        format!("source did not answer in {} s", limit.as_secs())
    })?;
    if done.status.success() { return Ok(done.stdout); }
    if serde_json::from_slice::<Value>(&done.stdout).ok().is_some_and(|v| v["status"] == "fail") {
        return Ok(done.stdout);
    }
    Err(format!("source exited with {}", done.status))
}

/// The last good answer of the Claude usage endpoint lives on disk (`~/.cache/rustam/claude-usage.json`, with the
/// time it was read and, after an HTTP 429, the time before which the endpoint must not be asked again). The endpoint
/// rate-limits, and other clients (Claude Code's own /usage) share the limit: a refused or failed read returns the
/// stored numbers marked with their age, so the gauge never goes blank after a restart.
fn claude_cache(places: &crate::load::Places) -> PathBuf { places.paths.cache.join("claude-usage.json") }
fn read_claude_cache(places: &crate::load::Places) -> Option<Value> { fs::read(claude_cache(places)).ok().and_then(|b| serde_json::from_slice(&b).ok()) }
fn write_claude_cache(places: &crate::load::Places, v: &Value) {
    {
        let p = claude_cache(places);
        let _ = super::atomic_write(&p, v.to_string().as_bytes());
    }
}
/// Pools from the stored answer, each detail marked "as of HH:MM" plus why it was not re-read.
fn cached_claude(cache: &Value, why: &str) -> Option<Vec<Pool>> {
    let body = cache["body"].as_str()?;
    let mut pools = parse_claude(body.as_bytes()).ok()?;
    let at = cache["read_at"].as_i64().and_then(|t| Local.timestamp_opt(t, 0).single())?;
    let age = if at.date_naive() == Local::now().date_naive() { at.format("%H:%M").to_string() } else { at.format("%a %H:%M").to_string() };
    for p in &mut pools { p.detail = format!("{} · as of {age} ({why})", p.detail); }
    Some(pools)
}
pub fn fetch_claude(places: &crate::load::Places) -> Result<Vec<Pool>, String> {
    let now = Local::now().timestamp();
    let cache = read_claude_cache(places).unwrap_or(Value::Null);
    if let Some(until) = cache["retry_after"].as_i64().filter(|t| *t > now) {
        if let Some(pools) = cached_claude(&cache, "rate limited") { return Ok(pools); }
        return Err(format!("Claude usage rate limited for {} s", until - now));
    }
    let result = request_claude(places.home.as_deref());
    match result {
        Ok(body) => match parse_claude(body.as_bytes()) {
            Ok(pools) => { write_claude_cache(places, &serde_json::json!({ "body": body, "read_at": now })); Ok(pools) }
            // an answer that is no usage answer (an error page sent as a success) is a failed read like any other
            Err(error) => cached_claude(&cache, "last read failed").ok_or(error),
        },
        Err((error, retry)) => {
            let mut cache = if cache.is_object() { cache } else { serde_json::json!({}) };
            if let Some(secs) = retry { cache["retry_after"] = Value::from(now + secs); write_claude_cache(places, &cache); }
            cached_claude(&cache, if retry.is_some() { "rate limited" } else { "last read failed" }).ok_or(error)
        }
    }
}
/// One request to the usage endpoint: the body on HTTP 200; otherwise the error and, for HTTP 429, how many seconds to
/// wait (the server's Retry-After, at least 60 s, 300 s when it sends none).
fn request_claude(home: Option<&Path>) -> Result<String, (String, Option<i64>)> {
    let fail = |e: String| (e, None);
    let home = home.ok_or_else(|| fail("home directory missing".into()))?;
    let credentials = fs::read(home.join(".claude/.credentials.json")).map_err(|_| fail("Claude: re-login needed".into()))?;
    let v: Value = serde_json::from_slice(&credentials).map_err(|_| fail("Claude: re-login needed".into()))?;
    let token = v["claudeAiOauth"]["accessToken"].as_str().ok_or_else(|| fail("Claude: re-login needed".into()))?;
    let mut curl = Command::new("curl");
    curl.args(["-sS", "--max-time", "15", "-K", "-", "-w", "\n%{http_code} %header{retry-after}", "https://api.anthropic.com/api/oauth/usage"]);
    // The bearer token travels only through curl's stdin pipe, never its arguments or logs.
    let config = format!("header = \"Authorization: Bearer {token}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\n");
    let output = proc::run_bounded(curl, Some(config.as_bytes()), Duration::from_secs(20), SOURCE_OUTPUT_CAP).map_err(|e| fail(e.to_string()))?;
    if !output.status.success() { return Err(fail("Claude usage request failed".into())); }
    let split = output.stdout.iter().rposition(|b| *b == b'\n').ok_or_else(|| fail("Claude response missing status".into()))?;
    let (body, tail) = (&output.stdout[..split], String::from_utf8_lossy(&output.stdout[split + 1..]).to_string());
    let mut tail = tail.split_whitespace();
    let status = tail.next().unwrap_or("000");
    if status == "401" || status == "403" { return Err(fail("Claude: re-login needed".into())); }
    if status == "429" {
        let wait = tail.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(300).max(60);
        return Err(("Claude usage request failed (HTTP 429)".into(), Some(wait)));
    }
    if status != "200" { return Err(fail(format!("Claude usage request failed (HTTP {status})"))); }
    Ok(String::from_utf8_lossy(body).into_owned())
}

fn rollout_files(dir: &Path, files: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() { rollout_files(&path, files); }
            else if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rollout-") && n.to_string_lossy().ends_with(".jsonl")) { files.push(path); }
        }
    }
}
pub fn fetch_codex(home: Option<&Path>) -> Result<Vec<Pool>, String> {
    let home = home.ok_or("home directory missing")?;
    let mut files = Vec::new(); rollout_files(&home.join(".codex/sessions"), &mut files);
    files.sort_by_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
    for path in files {
        if let Ok(bytes) = fs::read(path) { if let Ok(pools) = parse_codex(&bytes, Local::now()) { return Ok(pools); } }
    }
    Err("No Codex rate limit event found".into())
}
pub fn fetch_agy(account: &str) -> Result<Vec<Pool>, String> {
    // How each account is started (its HOME and session bus) is said in one place only: ~/.local/bin/agy-as.
    // Setting HOME here alone once answered with the MAIN account under "second" and cost the second account its
    // login (15.–16.11.2026, setup register P250).
    let mut cmd = Command::new("agy-as");
    cmd.args([account, "-p", "/usage", "--output-format", "json"]);
    // a sign-in prompt waits 60 s; it is recognised after 20
    parse_agy(&command(cmd, Duration::from_secs(20))?, account, Local::now())
}
pub fn fetch_flow(home: Option<&Path>, account: &str) -> Result<Vec<Pool>, String> {
    let script = home.ok_or("home directory missing")?.join("ai/claude/google-gen/flow/run.sh");
    let mut cmd = Command::new(script);
    cmd.args(["credits", "user", "--json"]).env("FLOW_ACCOUNT", account).env("GFLOW_CLI_LEASE_WAIT_SECONDS", "20");
    parse_flow(&command(cmd, Duration::from_secs(60))?, account)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shorts(p: &[Pool]) -> Vec<&str> { p.iter().map(|x| x.short.as_str()).collect() }
    #[test] fn claude_fixture() {
        let p=parse_claude(include_bytes!("../../tests/fixtures/usage/claude.json")).unwrap();
        assert!(p.iter().any(|x| x.name=="Claude — 5 hours")); assert!(p.iter().any(|x| x.name.contains("Fable")));
        assert_eq!(shorts(&p), ["5h", "Week", "Fable"]);
        assert!(p.iter().all(|x| x.resets_at.is_some()));
    }
    #[test] fn claude_week_without_the_five_hours_and_with_the_share_of_one_model() {
        // the shape of the answer of 16.11.2026: no 5-hour window, the Fable limit and its share of the week
        let body = br#"{"five_hour":null,"seven_day":{"utilization":37.0,"resets_at":"2026-11-19T01:00:00+00:00"},
            "limits":[{"kind":"weekly_all","percent":37,"resets_at":"2026-11-19T01:00:00+00:00","scope":null},
                {"kind":"weekly_scoped","percent":24,"resets_at":"2026-11-19T01:00:00+00:00","scope":{"model":{"display_name":"Fable"}}}],
            "weekly_scoped_shares":[{"limit_index":1,"used_percent_of_weekly":12,"allowance_percent_of_weekly":50}]}"#;
        let p = parse_claude(body).unwrap();
        assert_eq!(shorts(&p), ["Week", "Fable"]);
        assert_eq!((p[0].name.as_str(), p[0].used_percent, p[0].week_share), (CLAUDE_WEEK, Some(37.0), None));
        assert_eq!((p[1].used_percent, p[1].week_share), (Some(24.0), Some(12.0)));
    }
    #[test] fn a_bucket_of_one_gemini_model_is_named_by_the_model() {
        // `agy -p /usage` of 16.11.2026 (its text table: "Gemini 4 Argon\tGemini 4 Argon Weekly Limit\t0%\t…"), as the
        // JSON answer gives it: a zero left out (`omitempty`)
        let json = agy_json(&[
            ("Gemini Models", &[("Weekly Limit Remaining", "weekly", Some(0.46), Some("2026-11-22T00:11:09Z")), ("Five Hour Limit Remaining", "5h", Some(1.0), Some("2026-11-16T06:39:43Z"))]),
            ("Claude and GPT models", &[("Weekly Limit Remaining", "weekly", Some(0.03), Some("2026-11-22T00:03:23Z")), ("Five Hour Limit Remaining", "5h", Some(1.0), Some("2026-11-16T06:39:43Z"))]),
            ("Gemini 4 Argon", &[("Gemini 4 Argon Weekly Limit", "weekly", None, Some("2026-11-22T00:11:04Z"))]),
        ]);
        let read = DateTime::parse_from_rfc3339("2026-11-16T01:39:43Z").unwrap().with_timezone(&Local);
        let p = parse_agy(&json, "main", read).unwrap();
        assert_eq!(shorts(&p), ["Gemini 5h", "Gemini Week", "Claude+GPT 5h", "Claude+GPT Week", "Argon Week"]);
        assert_eq!(p[3].used_percent, Some(97.0));
        assert_eq!((p[4].used_percent, p[4].detail.as_str()), (None, "0% (agy does not say: used or left)"));
        assert!(p[3].resets_at.is_some() && p[4].resets_at.is_some(), "a window in use keeps its reset time");
    }
    #[test] fn an_unused_window_and_the_unset_time_of_1970_have_no_reset_time() {
        // `agy-as main|second -p /usage --output-format json` of 26.11.2026: nothing used since the reset; main gives
        // 1970-01-01 for its "Claude and GPT models", second the time of the reading plus the window
        let read = DateTime::parse_from_rfc3339("2026-11-26T01:22:40Z").unwrap().with_timezone(&Local);
        for (account, bytes) in [("main", include_bytes!("../../tests/fixtures/usage/agy-main-2026-11-26.json").as_slice()), ("second", include_bytes!("../../tests/fixtures/usage/agy-second-2026-11-26.json").as_slice())] {
            let p = parse_agy(bytes, account, read).unwrap();
            assert_eq!(shorts(&p), ["Gemini 5h", "Gemini Week", "Claude+GPT 5h", "Claude+GPT Week"]);
            for pool in &p {
                assert_eq!((pool.used_percent, pool.resets_at, pool.detail.as_str()), (Some(0.0), None, "not used since the window reset"), "{account}: {}", pool.name);
            }
        }
        // a window in use whose reset time agy does not give: no time, and the row says so
        let p = parse_agy(&agy_json(&[("Claude and GPT models", &[("Weekly Limit Remaining", "weekly", Some(0.4), Some("1970-01-01T00:00:00Z"))])]), "main", read).unwrap();
        assert_eq!((p[0].used_percent, p[0].resets_at, p[0].detail.as_str()), (Some(60.0), None, "agy gives no reset time"));
    }
    #[test] fn codex_fixture() {
        let fixture = include_bytes!("../../tests/fixtures/usage/codex.jsonl");
        let before = Local.timestamp_opt(0, 0).single().unwrap();
        let p=parse_codex(fixture, before).unwrap(); assert_eq!(p.len(),2);
        assert_eq!(shorts(&p), ["5h", "Week"]);
        assert!(p.iter().all(|pool| pool.resets_at.is_some_and(|at| at > before)), "the fixture's windows carry reset times");
        // read after both windows have reset: nothing used since, and no reset time of a window that is over
        let later = parse_codex(fixture, p.iter().filter_map(|pool| pool.resets_at).max().unwrap()).unwrap();
        assert!(later.iter().all(|pool| pool.used_percent == Some(0.0) && pool.resets_at.is_none()), "{later:?}");
    }
    /// A bucket as the JSON answer of `agy -p /usage --output-format json` gives it: (name, window, left, reset time),
    /// a missing value left out as agy's `omitempty` leaves it.
    type AgyBucket<'a> = (&'a str, &'a str, Option<f64>, Option<&'a str>);
    fn agy_json(groups: &[(&str, &[AgyBucket])]) -> Vec<u8> {
        let groups: Vec<Value> = groups.iter().map(|(name, buckets)| serde_json::json!({
            "name": name,
            "buckets": buckets.iter().map(|(label, window, left, reset)| {
                let mut b = serde_json::json!({"name": label, "window": window});
                if let Some(left) = left { b["remaining_fraction"] = (*left).into(); }
                if let Some(reset) = reset { b["reset_time"] = (*reset).into(); }
                b
            }).collect::<Vec<_>>(),
        })).collect();
        serde_json::to_vec(&serde_json::json!({"status": "SUCCESS", "command": {"name": "usage", "data": {"groups": groups}}})).unwrap()
    }
    /// RU-105: the limits are read from the groups and buckets of the JSON answer, not from the text table agy prints
    /// for a person. The text table of 02.11.2026 (`Gemini Models 82% / 97%`, `Claude and GPT models 0%`, its five
    /// hours "disabled") as the JSON gives it: nothing left is a bucket without `remaining_fraction`, and "disabled" one
    /// without a reset time too. The text table itself is no answer.
    #[test] fn agy_limits_are_read_from_the_json_answer() {
        let json = agy_json(&[
            ("Gemini Models", &[("Weekly Limit Remaining", "weekly", Some(0.82), Some("2026-11-07T16:22:47Z")), ("Five Hour Limit Remaining", "5h", Some(0.97), Some("2026-11-02T17:55:52Z"))]),
            ("Claude and GPT models", &[("Weekly Limit Remaining", "weekly", None, Some("2026-11-07T16:24:42Z")), ("Five Hour Limit Remaining", "5h", None, None)]),
        ]);
        let read = DateTime::parse_from_rfc3339("2026-11-02T12:00:00Z").unwrap().with_timezone(&Local);
        let p = parse_agy(&json, "second", read).unwrap();
        assert_eq!(shorts(&p), ["Gemini 5h", "Gemini Week", "Claude+GPT 5h", "Claude+GPT Week"]);
        assert_eq!(p.iter().map(|pool| pool.used_percent.map(f64::round)).collect::<Vec<_>>(), [Some(3.0), Some(18.0), None, Some(100.0)]);
        assert_eq!((p[2].detail.as_str(), p[2].resets_at), ("disabled", None));
        assert!(p[1].resets_at.is_some() && p[3].resets_at.is_some());
        assert_eq!(p[0].name, "Antigravity second — Gemini Models · Five Hour Limit");
        let text = "Gemini Models\tWeekly Limit Remaining\t82%\t2026-11-07T16:22:47Z\n";
        assert!(parse_agy(text.as_bytes(), "second", read).is_err(), "the text table is not read");
    }
    #[test] fn flow_fixture() {
        for (account, bytes) in [("second", include_bytes!("../../tests/fixtures/usage/flow-second.json").as_slice()), ("main", include_bytes!("../../tests/fixtures/usage/flow-main.json").as_slice())] {
            let p=parse_flow(bytes,account).unwrap(); assert!(p[0].detail.contains("remaining"));
        }
        let p=parse_flow(include_bytes!("../../tests/fixtures/usage/flow-second.json"),"second").unwrap();
        assert_eq!(p[0].short, "1\u{202f}050 cr");
    }
    #[test] fn reset_column() {
        let now = Local.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        assert_eq!(reset_label(now + chrono::Duration::hours(4), now), (now + chrono::Duration::hours(4)).format("%H:%M").to_string());
        let later = now + chrono::Duration::hours(30);
        assert_eq!(reset_label(later, now), later.format("%a").to_string());
    }
    #[test] fn the_reset_column_changes_once_at_the_exact_moment() {
        let now = Local.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let later = now + chrono::Duration::hours(30);
        let turn = reset_label_changes(later, now).unwrap();
        assert_eq!(turn, now + chrono::Duration::hours(6) + chrono::Duration::nanoseconds(1));
        let before = turn - chrono::Duration::nanoseconds(1);
        assert_eq!((reset_label(later, before), reset_label(later, turn)), (later.format("%a").to_string(), later.format("%H:%M").to_string()));
        assert_eq!(reset_label_changes(later, turn), None, "HH:MM from then on");
        assert_eq!(reset_label_changes(now - chrono::Duration::hours(1), now), None, "a past reset stays HH:MM");
    }
    #[test] fn labels_trim() { assert_eq!(trim_label("A very long bucket name", 14).chars().count(), 14); assert_eq!(trim_label(" ab ", 14), "ab"); }
}
