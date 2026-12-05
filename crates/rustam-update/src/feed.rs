//! The release feed: one signed file that says whether a newer build exists and where it is.
//!
//! The file is an asset of the project's latest release. It carries the manifest as one JSON string and the minisign
//! signature of exactly those bytes, so the two can never mismatch. The manifest is parsed only after the signature
//! verified against a key compiled into the program. The network is behind [`Transport`]: this module reads bytes,
//! it opens no connection itself.

use minisign_verify::{PublicKey, Signature};
use crate::app::App;
use rustam_build::Build;
use serde::Deserialize;
use serde_json::Value;
use std::ffi::OsString;
use std::sync::OnceLock;
use std::time::Duration;

/// Where the feed is, when the environment names nothing else.
pub const ADDRESS: &str = "https://github.com/Rustam2704/rustam/releases/latest/download/update.json";
/// Bytes of the feed file may not exceed this.
pub const FEED_LIMIT: u64 = 64 * 1024;
/// The whole check of the feed may take this long.
pub const CHECK_WITHIN: Duration = Duration::from_secs(30);
/// Sizes in a manifest may not exceed this.
const SIZE_LIMIT: u64 = 1 << 30;
/// The only manifest format this build reads.
const SCHEMA: u64 = 1;
/// The only channel this build takes releases from.
const CHANNEL: &str = "stable";

/// The app's feed address, or what its feed variable names when it names something.
pub fn address(app: &App, lookup: &dyn Fn(&str) -> Option<OsString>) -> String {
    match lookup(app.feed_variable).map(|value| value.to_string_lossy().trim().to_string()) {
        Some(named) if !named.is_empty() => named,
        _ => app.feed.to_string(),
    }
}

/// The platform key of this build: `x86_64-v3-linux-gnu` on x86_64, `aarch64-linux-gnu` on aarch64, else
/// `<arch>-linux-gnu` (no artifact will match, and the program says there is no build for this system).
pub fn platform() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| match std::env::consts::ARCH {
        "x86_64" => "x86_64-v3-linux-gnu".to_string(),
        other => format!("{other}-linux-gnu"),
    })
}

/// One GET. The network implements it in the program; tests implement it in memory.
pub trait Transport {
    /// Calls `sink` with the body's bytes as they come; more than `limit` bytes is [`Trouble::TooBig`]. The whole call
    /// (connecting, the answer, every byte of the body) may take `within` and no longer: later is `Slow`.
    fn get(&self, url: &str, limit: u64, within: Duration, sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>) -> Result<(), Trouble>;

    /// [`Transport::get`] of the part of the body that starts at byte `from`, for a download that was cut. `start(at)`
    /// is called exactly once, before the first `sink` call, with the offset the body really begins at: `from` when
    /// the server honoured the range, `0` when it sent the whole file again. `limit` is the most bytes wanted after
    /// `from`; a body that begins at 0 may be `from + limit` bytes long. The default knows no ranges: it always
    /// begins at 0.
    fn get_from(
        &self,
        url: &str,
        from: u64,
        limit: u64,
        within: Duration,
        start: &mut dyn FnMut(u64) -> std::io::Result<()>,
        sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<(), Trouble> {
        start(0).map_err(|e| Trouble::Other(e.to_string()))?;
        self.get(url, limit.saturating_add(from), within, sink)
    }
}

/// Why a GET failed, as far as the user can act on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// No route, no name, timed out.
    Offline(String),
    /// The whole call did not finish within its time although bytes kept coming: the line is too slow for it.
    Slow,
    /// An HTTP status.
    Refused(u16),
    /// The TLS handshake or the certificate.
    Untrusted(String),
    TooBig,
    Other(String),
}

impl Trouble {
    /// One sentence for the user.
    pub fn text(&self) -> String {
        match self {
            Trouble::Offline(why) => format!("No connection ({why})"),
            Trouble::Slow => "The connection is too slow: the answer did not finish in its time".to_string(),
            Trouble::Refused(status) => format!("GitHub answered {status}"),
            Trouble::Untrusted(why) => format!("The connection is not trusted ({why})"),
            Trouble::TooBig => "The update list is larger than it should be".to_string(),
            Trouble::Other(why) => format!("The update list could not be fetched ({why})"),
        }
    }
}

/// The build a release offers for this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub url: String,
    /// Bytes of the archive.
    pub size: u64,
    /// Lowercase hex of the archive's SHA-256.
    pub sha256: String,
    /// Bytes once unpacked.
    pub unpacked: u64,
}

/// A newer release, with the build for this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub date: String,
    pub notes_url: String,
    /// The oldest version whose running sessions the new build can take over, when the release says.
    pub attaches_sessions_from: Option<String>,
    pub artifact: Artifact,
}

/// The answer to "is there a newer build".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Nothing newer: `published` is the version the list offers (`None` when the list is of another channel).
    UpToDate { published: Option<String> },
    Available(Release),
    /// A newer version exists but has no artifact for the platform.
    NoBuildForThisPlatform { version: String },
    Failed(Why),
}

/// Why a check failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    Transport(Trouble),
    /// The body is not the JSON the feed is made of.
    NotAFeed(String),
    /// No compiled key verifies the signature.
    BadSignature,
    /// This build has no release key.
    NoKeys,
    /// The manifest's schema is newer than this build reads.
    NewerFormat,
    /// Signed but wrong; names the field.
    BadManifest(String),
}

impl Why {
    /// One sentence for the user.
    pub fn text(&self, app: &App) -> String {
        match self {
            Why::Transport(trouble) => trouble.text(),
            Why::NotAFeed(why) => format!("The update list is not in the expected form ({why})"),
            Why::BadSignature => "The update list is not signed by a release key".to_string(),
            Why::NoKeys => "This build has no release key, so it cannot trust an update list".to_string(),
            Why::NewerFormat => format!("This {} is too old to read the update list", app.name),
            Why::BadManifest(field) => format!("The update list is wrong in {field}"),
        }
    }
}

/// The feed file: the manifest as one string and the signature of its bytes. Other keys are ignored.
#[derive(Deserialize)]
struct Outer {
    manifest: String,
    signature: String,
}

/// `a.b.c` as three numbers; anything else does not parse.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let mut found = [0; 3];
    for slot in &mut found {
        let part = parts.next()?;
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) || !part.bytes().all(|b| b.is_ascii_digit()) { return None }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(found)
}

/// Does any of `keys` verify `signature` over `bytes`? A key that does not parse is skipped.
fn verified(keys: &[&str], signature: &str, bytes: &[u8]) -> bool {
    let Ok(signature) = Signature::decode(signature) else { return false };
    keys.iter()
        .filter_map(|key| PublicKey::from_base64(key.trim()).ok())
        .any(|key| key.verify(bytes, &signature, false).is_ok())
}

fn bad(field: &str) -> Why { Why::BadManifest(field.to_string()) }

fn text_of<'a>(manifest: &'a Value, field: &str) -> Result<&'a str, Why> {
    manifest.get(field).and_then(Value::as_str).filter(|text| !text.is_empty()).ok_or_else(|| bad(field))
}

fn size_of(artifact: &Value, platform: &str, field: &str) -> Result<u64, Why> {
    artifact
        .get(field)
        .and_then(Value::as_u64)
        .filter(|size| (1..=SIZE_LIMIT).contains(size))
        .ok_or_else(|| Why::BadManifest(format!("artifacts.{platform}.{field}")))
}

fn artifact_of(found: &Value, platform: &str, address: &str) -> Result<Artifact, Why> {
    let field = |name: &str| Why::BadManifest(format!("artifacts.{platform}.{name}"));
    if !found.is_object() { return Err(Why::BadManifest(format!("artifacts.{platform}"))) }
    let url = found.get("url").and_then(Value::as_str).filter(|url| !url.is_empty()).ok_or_else(|| field("url"))?;
    // a feed on https may not send the download anywhere else; a stand's local feed may name local places
    if address.starts_with("https://") && !url.starts_with("https://") { return Err(field("url")) }
    let size = size_of(found, platform, "size")?;
    let unpacked = size_of(found, platform, "unpacked")?;
    let sha256 = found
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| field("sha256"))?;
    Ok(Artifact { url: url.to_string(), size, sha256: sha256.to_string(), unpacked })
}

/// The manifest, already verified, against the running build.
fn judge(manifest: &str, address: &str, own: &Build, platform: &str) -> Check {
    let manifest: Value = match serde_json::from_str(manifest) {
        Ok(value @ Value::Object(_)) => value,
        _ => return Check::Failed(bad("manifest")),
    };
    match manifest.get("schema").and_then(Value::as_u64) {
        Some(schema) if schema > SCHEMA => return Check::Failed(Why::NewerFormat),
        Some(SCHEMA) => {}
        _ => return Check::Failed(bad("schema")),
    }
    match manifest.get("channel").and_then(Value::as_str) {
        Some(CHANNEL) => {}
        // a file of another channel offers nothing to this build
        Some(_) => return Check::UpToDate { published: None },
        None => return Check::Failed(bad("channel")),
    }
    let version = match text_of(&manifest, "version") {
        Ok(version) => version,
        Err(why) => return Check::Failed(why),
    };
    let Some(offered) = numbers(version) else { return Check::Failed(bad("version")) };
    let attaches = match manifest.get("attaches_sessions_from") {
        None | Some(Value::Null) => None,
        Some(Value::String(from)) if numbers(from).is_some() => Some(from.clone()),
        Some(_) => return Check::Failed(bad("attaches_sessions_from")),
    };
    let (date, notes_url) = match (text_of(&manifest, "date"), text_of(&manifest, "notes_url")) {
        (Ok(date), Ok(notes_url)) => (date, notes_url),
        (Err(why), _) | (_, Err(why)) => return Check::Failed(why),
    };
    let Some(artifacts) = manifest.get("artifacts").and_then(Value::as_object) else { return Check::Failed(bad("artifacts")) };
    // only a newer build is offered: an older, validly signed file never moves the program back. With equal versions
    // a release is newer than a developer build (`Build::partial_cmp`), so a developer build is offered its release.
    match numbers(&own.version) {
        Some(mine) if offered > mine || (offered == mine && !own.release) => {}
        _ => return Check::UpToDate { published: Some(version.to_string()) },
    }
    let Some(found) = artifacts.get(platform) else {
        return Check::NoBuildForThisPlatform { version: version.to_string() };
    };
    match artifact_of(found, platform, address) {
        Ok(artifact) => Check::Available(Release {
            version: version.to_string(),
            date: date.to_string(),
            notes_url: notes_url.to_string(),
            attaches_sessions_from: attaches,
            artifact,
        }),
        Err(why) => Check::Failed(why),
    }
}

/// Fetch the feed at `address`, verify it against `keys`, and say whether it offers a build newer than `own` for
/// `platform`. Equal or lower versions are `UpToDate` (except an equal release for a developer build); so is a version of `own` that is not `a.b.c` (it cannot be
/// compared, and nothing is offered on a guess).
pub fn check(transport: &dyn Transport, address: &str, keys: &[&str], own: &Build, platform: &str) -> Check {
    // A build with no key could trust no answer: it asks nothing (and tells nobody that it runs).
    if keys.is_empty() { return Check::Failed(Why::NoKeys) }
    let mut body = Vec::new();
    let mut over = false;
    let got = transport.get(address, FEED_LIMIT, CHECK_WITHIN, &mut |chunk| {
        if (body.len() + chunk.len()) as u64 > FEED_LIMIT {
            over = true;
            return Err(std::io::Error::other("the feed is too big"));
        }
        body.extend_from_slice(chunk);
        Ok(())
    });
    if over { return Check::Failed(Why::Transport(Trouble::TooBig)) }
    if let Err(trouble) = got { return Check::Failed(Why::Transport(trouble)) }
    let outer: Outer = match serde_json::from_slice(&body) {
        Ok(outer) => outer,
        Err(why) => return Check::Failed(Why::NotAFeed(why.to_string())),
    };
    if !verified(keys, &outer.signature, outer.manifest.as_bytes()) { return Check::Failed(Why::BadSignature) }
    judge(&outer.manifest, address, own, platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::RUSTAM;
    use minisign::KeyPair;
    use serde_json::json;
    use std::io::Cursor;

    const HTTPS: &str = "https://example.test/update.json";
    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    struct Memory(Result<Vec<u8>, Trouble>);

    impl Transport for Memory {
        fn get(&self, _url: &str, limit: u64, _within: Duration, sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>) -> Result<(), Trouble> {
            let body = self.0.clone()?;
            if body.len() as u64 > limit { return Err(Trouble::TooBig) }
            for chunk in body.chunks(1000) {
                sink(chunk).map_err(|why| Trouble::Other(why.to_string()))?;
            }
            Ok(())
        }
    }

    /// A transport that ignores the limit and sends everything, to see that the check holds the line itself.
    struct Careless(usize);

    impl Transport for Careless {
        fn get(&self, _url: &str, _limit: u64, _within: Duration, sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>) -> Result<(), Trouble> {
            sink(&vec![b' '; self.0]).map_err(|why| Trouble::Other(why.to_string()))
        }
    }

    #[test]
    fn version_numbers_are_canonical() {
        assert_eq!(numbers("0.3.10"), Some([0, 3, 10]));
        assert_eq!(numbers("10.0.0"), Some([10, 0, 0]));
        for odd in ["00.3.0", "0.02.0", "0.3.00", "01.0.0", "0.3", "0.3.0.1", "0.3.0+x", "", "0..1"] {
            assert_eq!(numbers(odd), None, "{odd:?}");
        }
    }

    #[test]
    fn the_check_asks_for_thirty_seconds() {
        struct Asks(std::cell::Cell<Option<Duration>>);
        impl Transport for Asks {
            fn get(&self, _url: &str, _limit: u64, within: Duration, _sink: &mut dyn FnMut(&[u8]) -> std::io::Result<()>) -> Result<(), Trouble> {
                self.0.set(Some(within));
                Err(Trouble::Offline("stop".into()))
            }
        }
        let asks = Asks(std::cell::Cell::new(None));
        let own = Build { version: "0.2.0".into(), release: true, commit: None, commit_time: None, dirty: false };
        let _ = check(&asks, HTTPS, &["key"], &own, "x");
        assert_eq!(asks.0.get(), Some(Duration::from_secs(30)));
    }

    struct Keys {
        public: String,
        secret: minisign::SecretKey,
    }

    fn keys() -> Keys {
        let pair = KeyPair::generate_unencrypted_keypair().unwrap();
        Keys { public: pair.pk.to_base64(), secret: pair.sk }
    }

    fn sign(key: &Keys, manifest: &str) -> String {
        let public = minisign::PublicKey::from_base64(&key.public).unwrap();
        let signed = minisign::sign(Some(&public), &key.secret, Cursor::new(manifest.as_bytes()), Some("trusted"), Some("untrusted"));
        signed.unwrap().to_string()
    }

    fn manifest(version: &str) -> Value {
        json!({
            "schema": 1, "channel": "stable", "version": version, "date": "2026-12-01",
            "notes_url": "https://example.test/notes",
            "attaches_sessions_from": "0.2.0",
            "artifacts": {
                "x86_64-v3-linux-gnu": { "url": "https://example.test/a.tar.gz", "size": 11_000_000, "sha256": HASH, "unpacked": 31_000_000 },
                "aarch64-linux-gnu": { "url": "https://example.test/b.tar.gz", "size": 10_000_000, "sha256": HASH, "unpacked": 30_000_000 },
            },
        })
    }

    fn feed_of(key: &Keys, manifest: &Value) -> Vec<u8> {
        let text = manifest.to_string();
        serde_json::to_vec(&json!({ "manifest": text, "signature": sign(key, &text), "extra": [1, 2] })).unwrap()
    }

    fn own(version: &str) -> Build { Build { version: version.into(), release: true, commit: None, commit_time: None, dirty: false } }

    fn run(body: Vec<u8>, address: &str, keys: &[&str], own_version: &str) -> Check {
        check(&Memory(Ok(body)), address, keys, &own(own_version), "x86_64-v3-linux-gnu")
    }

    fn signed_check(manifest: &Value, address: &str, own_version: &str) -> Check {
        let key = keys();
        run(feed_of(&key, manifest), address, &[&key.public], own_version)
    }

    fn failed(check: Check) -> Why {
        match check {
            Check::Failed(why) => why,
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn a_higher_version_is_offered_with_every_field() {
        let got = signed_check(&manifest("0.3.0"), HTTPS, "0.2.0");
        let want = Release {
            version: "0.3.0".into(),
            date: "2026-12-01".into(),
            notes_url: "https://example.test/notes".into(),
            attaches_sessions_from: Some("0.2.0".into()),
            artifact: Artifact { url: "https://example.test/a.tar.gz".into(), size: 11_000_000, sha256: HASH.into(), unpacked: 31_000_000 },
        };
        assert_eq!(got, Check::Available(want));
        let mut plain = manifest("0.3.0");
        plain.as_object_mut().unwrap().remove("attaches_sessions_from");
        match signed_check(&plain, HTTPS, "0.2.0") {
            Check::Available(release) => assert_eq!(release.attaches_sessions_from, None),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_a_higher_version_is_offered() {
        let published = |v: &str| Check::UpToDate { published: Some(v.into()) };
        assert_eq!(signed_check(&manifest("0.2.0"), HTTPS, "0.2.0"), published("0.2.0"));
        assert_eq!(signed_check(&manifest("0.1.9"), HTTPS, "0.2.0"), published("0.1.9"));
        assert!(matches!(signed_check(&manifest("0.10.0"), HTTPS, "0.9.0"), Check::Available(_)));
        assert_eq!(signed_check(&manifest("0.9.0"), HTTPS, "0.10.0"), published("0.9.0"));
        // a running build whose version is not a.b.c cannot be compared: nothing is offered
        assert_eq!(signed_check(&manifest("0.3.0"), HTTPS, "0.2"), published("0.3.0"));
    }

    #[test]
    fn a_developer_build_is_offered_its_release_and_newer_ones() {
        let key = keys();
        let developer = |v: &str| Build { release: false, ..own(v) };
        let dev_check = |offered: &str, mine: &str| check(&Memory(Ok(feed_of(&key, &manifest(offered)))), HTTPS, &[&key.public], &developer(mine), "x86_64-v3-linux-gnu");
        assert!(matches!(dev_check("0.2.0", "0.2.0"), Check::Available(r) if r.version == "0.2.0"));
        assert!(matches!(dev_check("0.3.0", "0.2.0"), Check::Available(r) if r.version == "0.3.0"));
        assert_eq!(dev_check("0.1.9", "0.2.0"), Check::UpToDate { published: Some("0.1.9".into()) });
    }

    #[test]
    fn a_missing_platform_is_told() {
        let key = keys();
        let got = check(&Memory(Ok(feed_of(&key, &manifest("0.3.0")))), HTTPS, &[&key.public], &own("0.2.0"), "riscv64-linux-gnu");
        assert_eq!(got, Check::NoBuildForThisPlatform { version: "0.3.0".into() });
        // not newer: nothing to say about platforms
        let got = check(&Memory(Ok(feed_of(&key, &manifest("0.2.0")))), HTTPS, &[&key.public], &own("0.2.0"), "riscv64-linux-gnu");
        assert_eq!(got, Check::UpToDate { published: Some("0.2.0".into()) });
    }

    #[test]
    fn the_signature_decides() {
        let (good, other, second) = (keys(), keys(), keys());
        let text = manifest("0.3.0").to_string();
        let outer = |manifest: &str, signature: &str| serde_json::to_vec(&json!({ "manifest": manifest, "signature": signature })).unwrap();
        let signature = sign(&good, &text);
        // one changed byte
        let changed = text.replace("0.3.0", "0.3.1");
        assert_eq!(failed(run(outer(&changed, &signature), HTTPS, &[&good.public], "0.2.0")), Why::BadSignature);
        // a key that is not in the list
        assert_eq!(failed(run(outer(&text, &signature), HTTPS, &[&other.public], "0.2.0")), Why::BadSignature);
        // the second of two keys, and an unparsable line before them
        let keys = ["not a key at all", other.public.as_str(), good.public.as_str()];
        assert!(matches!(run(outer(&text, &signature), HTTPS, &keys, "0.2.0"), Check::Available(_)));
        assert!(matches!(run(outer(&text, &signature), HTTPS, &[&second.public, &good.public], "0.2.0"), Check::Available(_)));
        // nothing but unparsable keys verifies nothing
        assert_eq!(failed(run(outer(&text, &signature), HTTPS, &["???"], "0.2.0")), Why::BadSignature);
        // a signature that is no signature
        assert_eq!(failed(run(outer(&text, "nonsense"), HTTPS, &[&good.public], "0.2.0")), Why::BadSignature);
        // no keys
        assert_eq!(failed(run(outer(&text, &signature), HTTPS, &[], "0.2.0")), Why::NoKeys);
    }

    #[test]
    fn this_build_trusts_the_release_key_and_the_spare_and_nothing_else() {
        let compiled = RUSTAM.keys();
        assert_eq!(compiled.len(), 2, "the release key and the spare");
        for line in &compiled { assert!(PublicKey::from_base64(line).is_ok(), "{line} is not a public key"); }
        // a feed signed with any other key is refused by this build
        let key = keys();
        assert_eq!(failed(run(feed_of(&key, &manifest("0.3.0")), HTTPS, &compiled, "0.2.0")), Why::BadSignature);
    }

    #[test]
    fn a_newer_format_is_told_only_after_the_signature() {
        let mut newer = manifest("0.3.0");
        newer["schema"] = json!(2);
        assert_eq!(failed(signed_check(&newer, HTTPS, "0.2.0")), Why::NewerFormat);
        let (signer, stranger) = (keys(), keys());
        assert_eq!(failed(run(feed_of(&signer, &newer), HTTPS, &[&stranger.public], "0.2.0")), Why::BadSignature);
        for wrong in [json!("1"), json!(null), json!(0), json!(-1), json!(1.5)] {
            let mut odd = manifest("0.3.0");
            odd["schema"] = wrong;
            assert_eq!(failed(signed_check(&odd, HTTPS, "0.2.0")), Why::BadManifest("schema".into()));
        }
    }

    #[test]
    fn another_channel_offers_nothing_and_extra_fields_are_ignored() {
        let mut preview = manifest("0.3.0");
        preview["channel"] = json!("preview");
        assert_eq!(signed_check(&preview, HTTPS, "0.2.0"), Check::UpToDate { published: None });
        let mut extra = manifest("0.3.0");
        extra["future"] = json!({ "a": [1] });
        extra["artifacts"]["x86_64-v3-linux-gnu"]["signature_of_archive"] = json!("later");
        extra["artifacts"]["riscv64-linux-gnu"] = json!("whatever a later build adds");
        assert!(matches!(signed_check(&extra, HTTPS, "0.2.0"), Check::Available(_)));
    }

    #[test]
    fn a_bad_manifest_names_the_field() {
        let artifact = |edit: &dyn Fn(&mut Value)| {
            let mut m = manifest("0.3.0");
            edit(&mut m["artifacts"]["x86_64-v3-linux-gnu"]);
            signed_check(&m, HTTPS, "0.2.0")
        };
        let named = |check: Check, field: &str| match failed(check) {
            Why::BadManifest(name) => assert!(name.contains(field), "{name} should name {field}"),
            other => panic!("{other:?}"),
        };
        named(artifact(&|a| a["url"] = json!("")), "url");
        named(artifact(&|a| { a.as_object_mut().unwrap().remove("url"); }), "url");
        named(artifact(&|a| a["size"] = json!(0)), "size");
        named(artifact(&|a| a["size"] = json!((1u64 << 30) + 1)), "size");
        named(artifact(&|a| a["size"] = json!("11")), "size");
        named(artifact(&|a| a["unpacked"] = json!(0)), "unpacked");
        named(artifact(&|a| a["unpacked"] = json!(-5)), "unpacked");
        named(artifact(&|a| a["sha256"] = json!("abc")), "sha256");
        named(artifact(&|a| a["sha256"] = json!(HASH.to_uppercase())), "sha256");
        named(artifact(&|a| a["sha256"] = json!("g".repeat(64))), "sha256");
        named(artifact(&|a| *a = json!(7)), "x86_64-v3-linux-gnu");
        assert!(matches!(artifact(&|a| a["size"] = json!(1u64 << 30)), Check::Available(_)));
        let top = |field: &str, value: Value| {
            let mut m = manifest("0.3.0");
            m[field] = value;
            signed_check(&m, HTTPS, "0.2.0")
        };
        named(top("version", json!("0.3")), "version");
        named(top("version", json!("0.3.0-rc1")), "version");
        named(top("version", json!("0.3.0.1")), "version");
        named(top("version", json!("a.b.c")), "version");
        named(top("version", json!(3)), "version");
        named(top("artifacts", json!([])), "artifacts");
        named(top("attaches_sessions_from", json!("old")), "attaches_sessions_from");
        named(top("attaches_sessions_from", json!(2)), "attaches_sessions_from");
        named(top("date", json!(null)), "date");
        named(top("notes_url", json!("")), "notes_url");
        named(top("channel", json!(null)), "channel");
        // signed, but the manifest is no object at all
        let key = keys();
        let text = "[1]";
        let feed = serde_json::to_vec(&json!({ "manifest": text, "signature": sign(&key, text) })).unwrap();
        named(run(feed, HTTPS, &[&key.public], "0.2.0"), "manifest");
    }

    #[test]
    fn the_download_stays_on_https_unless_the_feed_is_local() {
        let mut plain = manifest("0.3.0");
        plain["artifacts"]["x86_64-v3-linux-gnu"]["url"] = json!("http://example.test/a.tar.gz");
        assert_eq!(failed(signed_check(&plain, HTTPS, "0.2.0")), Why::BadManifest("artifacts.x86_64-v3-linux-gnu.url".into()));
        assert!(matches!(signed_check(&plain, "http://127.0.0.1:8000/update.json", "0.2.0"), Check::Available(_)));
        let mut local = manifest("0.3.0");
        local["artifacts"]["x86_64-v3-linux-gnu"]["url"] = json!("file:///tmp/a.tar.gz");
        assert!(matches!(signed_check(&local, "file:///tmp/update.json", "0.2.0"), Check::Available(_)));
        assert_eq!(failed(signed_check(&local, HTTPS, "0.2.0")), Why::BadManifest("artifacts.x86_64-v3-linux-gnu.url".into()));
    }

    #[test]
    fn a_body_that_is_too_big_or_not_a_feed_fails() {
        let key = keys();
        let limit = FEED_LIMIT as usize;
        let cases = [
            (Check::Failed(Why::Transport(Trouble::TooBig)), check(&Memory(Ok(vec![b' '; limit + 1])), HTTPS, &[&key.public], &own("0.2.0"), "p")),
            (Check::Failed(Why::Transport(Trouble::TooBig)), check(&Careless(limit + 1), HTTPS, &[&key.public], &own("0.2.0"), "p")),
        ];
        for (want, got) in cases { assert_eq!(got, want) }
        // exactly the limit passes the size check and fails as a feed
        assert!(matches!(failed(check(&Careless(limit), HTTPS, &[&key.public], &own("0.2.0"), "p")), Why::NotAFeed(_)));
        for body in [&b"not json"[..], b"[]", b"{}", br#"{"manifest": 1, "signature": "x"}"#, br#"{"manifest": "{}"}"#, b""] {
            assert!(matches!(failed(run(body.to_vec(), HTTPS, &[&key.public], "0.2.0")), Why::NotAFeed(_)), "{body:?}");
        }
        // a build with no key asks nothing: the missing key is told whatever the address would answer
        assert_eq!(failed(run(b"x".to_vec(), HTTPS, &[], "0.2.0")), Why::NoKeys);
        assert_eq!(failed(check(&Memory(Err(Trouble::Refused(404))), HTTPS, &[], &own("0.2.0"), "p")), Why::NoKeys);
        for trouble in [
            Trouble::Offline("no name".into()),
            Trouble::Refused(404),
            Trouble::Untrusted("certificate".into()),
            Trouble::TooBig,
            Trouble::Slow,
            Trouble::Other("odd".into()),
        ] {
            let got = check(&Memory(Err(trouble.clone())), HTTPS, &[&key.public], &own("0.2.0"), "p");
            assert_eq!(got, Check::Failed(Why::Transport(trouble)));
        }
    }

    #[test]
    fn the_address_and_the_keys_and_the_platform() {
        assert_eq!(address(&RUSTAM, &|_| None), ADDRESS);
        let named = |value: &'static str| move |name: &str| (name == "RUSTAM_UPDATE_FEED").then(|| OsString::from(value));
        assert_eq!(address(&RUSTAM, &named("http://127.0.0.1:9/update.json")), "http://127.0.0.1:9/update.json");
        assert_eq!(address(&RUSTAM, &named("")), ADDRESS);
        assert_eq!(address(&RUSTAM, &|name| (name == "OTHER").then(|| OsString::from("x"))), ADDRESS);
        let other = App { feed: "https://example.test/other.json", feed_variable: "OTHER_FEED", ..RUSTAM };
        assert_eq!(address(&other, &|_| None), other.feed);
        assert_eq!(address(&other, &|name| (name == "OTHER_FEED").then(|| OsString::from("https://example.test/new.json"))), "https://example.test/new.json");
        let platform = platform();
        if cfg!(target_arch = "x86_64") { assert_eq!(platform, "x86_64-v3-linux-gnu") }
        if cfg!(target_arch = "aarch64") { assert_eq!(platform, "aarch64-linux-gnu") }
        assert!(platform.ends_with("-linux-gnu"));
    }

    #[test]
    fn every_reason_has_its_own_sentence() {
        let all = [
            Why::Transport(Trouble::Offline("no name".into())),
            Why::Transport(Trouble::Refused(404)),
            Why::Transport(Trouble::Untrusted("certificate".into())),
            Why::Transport(Trouble::TooBig),
            Why::Transport(Trouble::Other("odd".into())),
            Why::NotAFeed("expected value".into()),
            Why::BadSignature,
            Why::NoKeys,
            Why::NewerFormat,
            Why::BadManifest("size".into()),
        ];
        let texts: Vec<String> = all.iter().map(|why| why.text(&RUSTAM)).collect();
        assert!(texts.iter().all(|text| !text.is_empty()));
        let mut unique = texts.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), texts.len(), "{texts:?}");
        assert_eq!(Why::Transport(Trouble::Refused(404)).text(&RUSTAM), "GitHub answered 404");
        assert!(Why::Transport(Trouble::Offline("timed out".into())).text(&RUSTAM).starts_with("No connection (timed out"));
        assert_eq!(Why::BadSignature.text(&RUSTAM), "The update list is not signed by a release key");
        assert_eq!(Why::NewerFormat.text(&RUSTAM), "This rustam is too old to read the update list");
        let other = App { name: "daemon", ..RUSTAM };
        assert_eq!(Why::NewerFormat.text(&other), "This daemon is too old to read the update list");
    }
}
