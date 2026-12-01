//! What a binary is: the workspace version plus the commit it was built from, when the build was told.
//!
//! The build is told through compile-time variables (`RUSTAM_BUILD_*`, set by `xtask`); a plain `cargo build` tells
//! nothing and gives a developer build with no commit.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// What a binary is: the workspace version plus the commit it was built from, when the build was told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The workspace version, without any suffix. Empty from a peer whose build says none: the message it came in
    /// still reads.
    #[serde(default)]
    pub version: String,
    /// A published release; false is a developer build.
    #[serde(default)]
    pub release: bool,
    /// Full hex of the commit.
    #[serde(default)]
    pub commit: Option<String>,
    /// The commit's committer time, unix seconds.
    #[serde(default)]
    pub commit_time: Option<u64>,
    /// Built from a tree with changes on top of the commit.
    #[serde(default)]
    pub dirty: bool,
}

/// A commit is 7 to 40 hex digits; anything else is not a commit.
fn commit_of(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    ((7..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())).then(|| text.to_ascii_lowercase())
}

fn time_of(text: Option<&str>) -> Option<u64> { text?.trim().parse().ok() }

/// `a.b.c` as three numbers; anything else does not parse.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let found = [parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?];
    parts.next().is_none().then_some(found)
}

/// The calendar date (year, month, day) of a day count since 1970-01-01, proleptic Gregorian (the days-to-civil
/// conversion of H. Hinnant).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A unix time as a UTC calendar date, `2026-11-29`.
fn date_of(seconds: u64) -> String {
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX / 86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The build of the program that calls it: the version of the CALLING crate and what its build was told through the
/// `RUSTAM_BUILD_*` variables. [`Build::own`] is the same for the crates of this workspace, whose version is this
/// crate's; a program with a version of its own uses this.
#[macro_export]
macro_rules! own {
    () => {
        $crate::Build::told(
            env!("CARGO_PKG_VERSION"),
            option_env!("RUSTAM_BUILD_RELEASE"),
            option_env!("RUSTAM_BUILD_COMMIT"),
            option_env!("RUSTAM_BUILD_COMMIT_TIME"),
            option_env!("RUSTAM_BUILD_DIRTY"),
        )
    };
}

impl Build {
    /// This binary: the version of this crate (the workspace's) and what the build was told.
    pub fn own() -> Build {
        Build::told(
            env!("CARGO_PKG_VERSION"),
            option_env!("RUSTAM_BUILD_RELEASE"),
            option_env!("RUSTAM_BUILD_COMMIT"),
            option_env!("RUSTAM_BUILD_COMMIT_TIME"),
            option_env!("RUSTAM_BUILD_DIRTY"),
        )
    }

    /// A build from the four told values (`"1"` is yes for the two flags). A program outside this workspace takes its
    /// own through [`own!`](crate::own).
    pub fn told(version: &str, release: Option<&str>, commit: Option<&str>, time: Option<&str>, dirty: Option<&str>) -> Build {
        Build {
            version: version.to_string(),
            release: release == Some("1"),
            commit: commit_of(commit),
            commit_time: time_of(time),
            dirty: dirty == Some("1"),
        }
    }

    /// The text after the program name: `0.2.0 (9fd2ba5, 2026-11-29)` for a release, `0.2.0-dev (…)` for a developer
    /// build, `0.2.0-dev (9fd2ba5 + changes, 2026-11-29)` for a dirty one, `0.2.0-dev` when nothing is known.
    pub fn label(&self) -> String {
        let mut text = self.version.clone();
        if !self.release { text.push_str("-dev") }
        let mut inside = Vec::new();
        if let Some(commit) = &self.commit {
            let short: String = commit.chars().take(7).collect();
            inside.push(if self.dirty { format!("{short} + changes") } else { short });
        }
        if let Some(time) = self.commit_time { inside.push(date_of(time)) }
        if !inside.is_empty() { text.push_str(&format!(" ({})", inside.join(", "))) }
        text
    }

    /// `"{program} {label}"`.
    pub fn line(&self, program: &str) -> String { format!("{program} {}", self.label()) }

    /// Which build is newer than `other`: `Greater` when this one is. The versions are compared as three numbers;
    /// with equal versions a release is newer than a developer build, two developer builds go by their commit time
    /// when both have it and it differs. Otherwise `None` ("cannot tell"), except for equal builds (`Equal`).
    pub fn age(&self, other: &Build) -> Option<Ordering> {
        if self == other { return Some(Ordering::Equal) }
        let (mine, theirs) = (numbers(&self.version)?, numbers(&other.version)?);
        match mine.cmp(&theirs) {
            Ordering::Equal => {}
            different => return Some(different),
        }
        if self.release != other.release { return Some(self.release.cmp(&other.release)) }
        if self.release { return None }
        match (self.commit_time, other.commit_time) {
            (Some(a), Some(b)) if a != b => Some(a.cmp(&b)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "9fd2ba5c0ffee0123456789abcdef0123456789a";
    // 2026-11-29 12:00:00 UTC
    const TIME: u64 = 1_795_953_600;

    fn build(version: &str, release: bool, commit: Option<&str>, time: Option<u64>, dirty: bool) -> Build {
        Build { version: version.into(), release, commit: commit.map(str::to_string), commit_time: time, dirty }
    }

    #[test]
    fn the_date_is_the_utc_calendar_date() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(951_782_400), "2000-02-29");
        assert_eq!(date_of(TIME), "2026-11-29");
        // 2024-12-31 23:59:59 and the next second, in a leap year
        assert_eq!(date_of(1_735_689_599), "2024-12-31");
        assert_eq!(date_of(1_735_689_600), "2025-01-01");
        assert_eq!(date_of(1_704_067_199), "2023-12-31");
    }

    #[test]
    fn the_label_tells_what_is_known() {
        assert_eq!(build("0.2.0", true, Some(COMMIT), Some(TIME), false).label(), "0.2.0 (9fd2ba5, 2026-11-29)");
        assert_eq!(build("0.2.0", false, Some(COMMIT), Some(TIME), false).label(), "0.2.0-dev (9fd2ba5, 2026-11-29)");
        assert_eq!(build("0.2.0", false, Some(COMMIT), Some(TIME), true).label(), "0.2.0-dev (9fd2ba5 + changes, 2026-11-29)");
        assert_eq!(build("0.2.0", false, None, None, false).label(), "0.2.0-dev");
        assert_eq!(build("0.2.0", true, None, None, false).label(), "0.2.0");
        assert_eq!(build("0.2.0", false, Some(COMMIT), None, false).label(), "0.2.0-dev (9fd2ba5)");
        assert_eq!(build("0.2.0", false, None, Some(TIME), false).label(), "0.2.0-dev (2026-11-29)");
        assert_eq!(build("0.2.0", false, None, None, false).line("rustam"), "rustam 0.2.0-dev");
    }

    #[test]
    fn what_the_build_is_told_is_checked() {
        let told = Build::told("0.1.0", Some("1"), Some("9FD2BA5"), Some("12"), Some("1"));
        assert_eq!(told, build("0.1.0", true, Some("9fd2ba5"), Some(12), true));
        let bad = Build::told("0.1.0", Some("0"), Some("xyz"), Some("soon"), Some("yes"));
        assert_eq!(bad, build("0.1.0", false, None, None, false));
        assert_eq!(Build::told("0.1.0", None, Some("abc123"), None, None).commit, None, "six digits are too few");
        assert_eq!(Build::told("0.1.0", None, Some(&"a".repeat(41)), None, None).commit, None, "41 digits are too many");
        assert_eq!(Build::told("0.1.0", None, Some("abcdef0"), None, None).commit.as_deref(), Some("abcdef0"));
        // a plain build tells nothing
        let own = Build::own();
        assert_eq!(own.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_newer_build_is_told_by_version_then_kind_then_time() {
        let dev = |v: &str, t: Option<u64>| build(v, false, Some(COMMIT), t, false);
        let rel = |v: &str| build(v, true, Some(COMMIT), Some(TIME), false);
        // versions as numbers, not text
        assert_eq!(dev("0.10.0", None).age(&dev("0.9.0", None)), Some(Ordering::Greater));
        assert_eq!(dev("0.1.0", None).age(&rel("0.1.1")), Some(Ordering::Less));
        assert_eq!(rel("1.0.0").age(&dev("0.9.9", Some(5))), Some(Ordering::Greater));
        // equal versions: a release beats a developer build
        assert_eq!(rel("0.2.0").age(&dev("0.2.0", Some(TIME))), Some(Ordering::Greater));
        assert_eq!(dev("0.2.0", Some(TIME)).age(&rel("0.2.0")), Some(Ordering::Less));
        // two developer builds: by commit time
        assert_eq!(dev("0.2.0", Some(10)).age(&dev("0.2.0", Some(20))), Some(Ordering::Less));
        assert_eq!(dev("0.2.0", Some(20)).age(&dev("0.2.0", Some(10))), Some(Ordering::Greater));
        // cannot tell: a time missing, equal times with different commits, two releases of one version that differ
        assert_eq!(dev("0.2.0", None).age(&dev("0.2.0", Some(10))), None);
        assert_eq!(dev("0.2.0", Some(10)).age(&dev("0.2.0", None)), None);
        let other = build("0.2.0", false, Some("1234567"), Some(10), false);
        assert_eq!(dev("0.2.0", Some(10)).age(&other), None);
        assert_eq!(rel("0.2.0").age(&build("0.2.0", true, Some("1234567"), Some(TIME), false)), None);
        // fully equal builds
        assert_eq!(dev("0.2.0", Some(10)).age(&dev("0.2.0", Some(10))), Some(Ordering::Equal));
        assert_eq!(build("0.2.0", false, None, None, false).age(&build("0.2.0", false, None, None, false)), Some(Ordering::Equal));
        // a version that is not a.b.c
        assert_eq!(dev("0.2", None).age(&dev("0.2.0", None)), None);
        assert_eq!(dev("0.2.0", None).age(&dev("0.2.0-rc1", None)), None);
        assert_eq!(dev("0.2.0.1", None).age(&dev("0.2.0", None)), None);
        // …but a build is as old as itself whatever its version looks like
        assert_eq!(dev("0.2.0-rc.1", Some(10)).age(&dev("0.2.0-rc.1", Some(10))), Some(Ordering::Equal));
    }

    #[test]
    fn a_bare_version_reads_with_the_defaults() {
        let got: Build = serde_json::from_str(r#"{"version":"0.1.0"}"#).unwrap();
        assert_eq!(got, build("0.1.0", false, None, None, false));
        // a build that names no version still reads (the message it came in is not lost for it)
        assert_eq!(serde_json::from_str::<Build>("{}").unwrap(), build("", false, None, None, false));
        let full = build("0.2.0", true, Some(COMMIT), Some(TIME), true);
        assert_eq!(serde_json::from_str::<Build>(&serde_json::to_string(&full).unwrap()).unwrap(), full);
    }
}
