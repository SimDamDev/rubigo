//! Catalog data model (mirrors `schema/app.schema.json` in the catalog repo) and loading.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::paths;

pub const DEFAULT_CATALOG: &str =
    "https://raw.githubusercontent.com/SimDamDev/rubigo-catalog/main/index.json";
/// minisign public key the catalog index is signed with
/// (`keys/rubigo-catalog.pub` in the rubigo-catalog repository).
pub const CATALOG_PUBLIC_KEY: &str = "RWT2iq88eIAQPrfAep/4SgVfzNv0P+iJmdDhKVXkzgv6IqXTpSqqpwfB";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub schema_version: u32,
    #[serde(default)]
    pub generated: Option<String>,
    pub topics: Vec<Topic>,
    pub apps: Vec<App>,
    /// The current release of Rubigo itself.
    #[serde(default)]
    pub rubigo: Option<LauncherRelease>,
    /// How a remote index was authenticated. Not part of the file; `None` for local files and
    /// directories.
    #[serde(skip)]
    pub signature: Option<SignatureStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherRelease {
    pub version: String,
    /// The release page, for the copies that cannot update themselves.
    pub page: String,
    #[serde(default)]
    pub files: Vec<LauncherFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherFile {
    pub platform: Platform,
    pub arch: Arch,
    pub url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureStatus {
    /// `index.json.minisig` verified against the catalog public key.
    Verified,
    /// RUBIGO_UNSIGNED_CATALOG=1 was set: the signature was not checked.
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Topic {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub developer: String,
    pub license: String,
    pub homepage: String,
    pub source_code: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub screenshots: Vec<String>,
    pub topics: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Present when every download installer is pinned to one release file with its hash.
    #[serde(default)]
    pub certified: Option<Certified>,
    /// Release notes of the last stable versions, newest first.
    #[serde(default)]
    pub releases: Vec<Release>,
    /// Published security flaws of the versions on offer, most serious first. Empty means that
    /// none was found, not that the app is safe.
    #[serde(default)]
    pub flaws: Vec<Flaw>,
    /// Flaws were published, and nobody checked all of them against the version on offer.
    #[serde(default)]
    pub flaws_unchecked: bool,
    /// What is known not to work well on some systems. Not about security, and never a reason to
    /// refuse an install.
    #[serde(default)]
    pub problems: Vec<Problem>,
    /// How settled the project is, when the catalog knows.
    #[serde(default)]
    pub maturity: Option<Maturity>,
    /// A newer release that the catalog does not offer yet.
    #[serde(default)]
    pub pending: Option<Pending>,
    /// The pinned version that ended published flaws of the one before.
    #[serde(default)]
    pub fix: Option<Fix>,
    pub installers: Vec<Installer>,
}

/// One version of an app, as plain text taken from its own release notes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub date: String,
    pub notes: String,
    /// `notes` is only the beginning.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub url: Option<String>,
}

impl Release {
    /// "artcraft-v0.41.1" -> "0.41.1"
    pub fn label(&self) -> &str {
        self.version
            .find(|c: char| c.is_ascii_digit())
            .map_or(&self.version, |i| &self.version[i..])
    }
}

/// `scripts/update.py` in the catalog repo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub version: String,
    /// `waiting` (too recent) or `blocked` (did not pass the checks).
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fix {
    pub version: String,
}

/// How settled a project is (`scripts/maturity.py` in the catalog repo). Not a mark of quality.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Maturity {
    /// `proven`, `early` or `sleeping`.
    pub level: String,
    /// When it started: "1999" or "2026-10".
    pub since: String,
}

impl Maturity {
    /// None for a level this version of Rubigo does not know.
    pub fn label(&self) -> Option<&'static str> {
        Some(match self.level.as_str() {
            "proven" => "Proven",
            "early" => "Early",
            "sleeping" => "Sleeping",
            _ => return None,
        })
    }

    pub fn meaning(&self) -> &'static str {
        match self.level.as_str() {
            "proven" => "An established project: at least 3 years old, and past version 1.0.",
            "early" => {
                "A young project: it may be good, but nobody knows yet whether it will last."
            }
            _ => "Nothing has moved for a year, or the project is closed: do not expect fixes.",
        }
    }
}

/// One published advisory (`scripts/advisories.py` in the catalog repo).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flaw {
    pub id: String,
    /// `critical`, `high`, `medium` or `low`.
    pub severity: String,
    pub date: String,
    pub url: String,
    /// The versions on offer that have it.
    pub versions: Vec<String>,
    /// First version without it, when there is one.
    #[serde(default)]
    pub fixed: Option<String>,
}

impl Flaw {
    pub fn serious(&self) -> bool {
        matches!(self.severity.as_str(), "critical" | "high")
    }
}

/// Something that does not work on some systems, written by hand in the app's file. It stays until it
/// is taken out of the catalog. Every field but the text may be missing or unknown: one bad entry must
/// not cost the user the whole catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Problem {
    /// `partial` (part of the app may fail) or `broken` (the app may not work at all).
    #[serde(default)]
    pub level: String,
    /// `windows`, `linux` or `macos`.
    #[serde(default)]
    pub platform: String,
    /// First version of Windows that has it, as `winver` shows it: "26300.10251".
    #[serde(default)]
    pub from: Option<String>,
    /// First version of Windows that no longer has it.
    #[serde(default)]
    pub before: Option<String>,
    pub text: String,
    /// Where to follow it.
    #[serde(default)]
    pub url: String,
    /// When it was last looked at.
    #[serde(default)]
    pub date: String,
}

impl Problem {
    pub fn broken(&self) -> bool {
        self.level == "broken"
    }

    /// Is the system `os`, at this version of Windows, one that has the problem? No when the entry
    /// names versions and one of them, or that of the system, cannot be read.
    fn touches(&self, os: &str, windows: Option<(u32, u32)>) -> bool {
        let compare = |bound: &Option<String>, ok: fn((u32, u32), (u32, u32)) -> bool| match bound {
            None => true,
            Some(b) => matches!((windows, windows_build(b)), (Some(v), Some(b)) if ok(v, b)),
        };
        self.platform == os
            && compare(&self.from, |v, from| v >= from)
            && compare(&self.before, |v, before| v < before)
    }
}

/// "26300.10251" -> (26300, 10251)
fn windows_build(text: &str) -> Option<(u32, u32)> {
    let (build, revision) = text.split_once('.')?;
    Some((build.parse().ok()?, revision.parse().ok()?))
}

/// The version of Windows of this computer, read once. None on the other systems.
fn this_windows() -> Option<(u32, u32)> {
    #[cfg(windows)]
    {
        static VERSION: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
        *VERSION.get_or_init(|| {
            let key = windows_registry::LOCAL_MACHINE
                .open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
                .ok()?;
            let build = key.get_string("CurrentBuildNumber").ok()?;
            Some((build.trim().parse().ok()?, key.get_u32("UBR").ok()?))
        })
    }
    #[cfg(not(windows))]
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Certified {
    pub level: String,
    pub date: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Linux,
    Windows,
    Macos,
}

impl Platform {
    pub fn current() -> Option<Self> {
        match std::env::consts::OS {
            "linux" => Some(Self::Linux),
            "windows" => Some(Self::Windows),
            "macos" => Some(Self::Macos),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows => "Windows",
            Self::Macos => "macOS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    pub fn current() -> Option<Self> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Self::X86_64),
            "aarch64" => Some(Self::Aarch64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installer {
    pub platform: Platform,
    #[serde(default)]
    pub arch: Vec<Arch>,
    #[serde(flatten)]
    pub kind: InstallerKind,
    #[serde(default)]
    pub run: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum InstallerKind {
    Flatpak {
        #[serde(rename = "ref")]
        flatpak_ref: String,
        #[serde(default = "default_remote")]
        remote: String,
    },
    Winget {
        package: String,
    },
    Homebrew {
        package: String,
        #[serde(default = "yes")]
        cask: bool,
    },
    Download(Download),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Download {
    pub format: DownloadFormat,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub github: Option<GithubRelease>,
    #[serde(default)]
    pub exec: Option<String>,
    #[serde(default = "yes")]
    pub strip_root: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadFormat {
    Appimage,
    Archive,
    Binary,
    Installer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubRelease {
    pub repo: String,
    pub asset: String,
}

fn default_remote() -> String {
    "flathub".into()
}

fn yes() -> bool {
    true
}

impl InstallerKind {
    pub fn label(&self) -> String {
        match self {
            Self::Flatpak { flatpak_ref, .. } => format!("Flatpak ({flatpak_ref})"),
            Self::Winget { package } => format!("winget ({package})"),
            Self::Homebrew { package, cask } => {
                format!(
                    "Homebrew {} ({package})",
                    if *cask { "cask" } else { "formula" }
                )
            }
            Self::Download(d) => match (&d.url, &d.github, &d.version) {
                (Some(_), _, Some(v)) => format!("Download (pinned {v})"),
                (Some(_), _, None) => "Download (pinned)".into(),
                (None, Some(gh), _) => format!("Download from GitHub releases ({})", gh.repo),
                (None, None, _) => "Direct download".into(),
            },
        }
    }
}

impl Installer {
    pub fn matches_host(&self) -> bool {
        Some(self.platform) == Platform::current()
            && (self.arch.is_empty() || Arch::current().is_some_and(|a| self.arch.contains(&a)))
    }
}

impl App {
    /// The known problems of this app on this computer, the worst first.
    pub fn problems_here(&self) -> Vec<&Problem> {
        let mut here: Vec<_> = (self.problems.iter())
            .filter(|p| p.touches(std::env::consts::OS, this_windows()))
            .collect();
        here.sort_by_key(|p| !p.broken());
        here
    }

    pub fn platforms(&self) -> Vec<Platform> {
        let mut out: Vec<Platform> = Vec::new();
        for i in &self.installers {
            if !out.contains(&i.platform) {
                out.push(i.platform);
            }
        }
        out
    }

    pub fn matches_query(&self, q: &str) -> bool {
        if q.is_empty() {
            return true;
        }
        let q = q.to_lowercase();
        [&self.name, &self.summary, &self.developer, &self.id]
            .iter()
            .any(|s| s.to_lowercase().contains(&q))
            || self.tags.iter().any(|t| t.to_lowercase().contains(&q))
    }
}

/// Load a catalog from an http(s) URL, an `index.json` file, or a checkout of the catalog repo
/// (directory with `topics.json` and `apps/*.json`). Remote catalogs are cached so the launcher
/// keeps working offline; returns the catalog and, when the cache was used, the fetch error.
pub fn load(source: &str) -> Result<(Catalog, Option<String>)> {
    if source.starts_with("http://") || source.starts_with("https://") {
        let cache = paths::cache_dir().join("index.json");
        let cache_sig = paths::cache_dir().join("index.json.minisig");
        let fetched = fetch_signed(source);
        let cached = std::fs::read_to_string(&cache)
            .ok()
            .map(|text| (text, std::fs::read_to_string(&cache_sig).ok()));
        match pick(&fetched, cached, verify)? {
            Picked::Fetched(cat) => {
                if let Ok((text, sig)) = &fetched {
                    let _ = std::fs::create_dir_all(paths::cache_dir());
                    let _ = std::fs::write(&cache, text);
                    let _ = match sig {
                        Some(s) => std::fs::write(&cache_sig, s),
                        None => std::fs::remove_file(&cache_sig),
                    };
                }
                Ok((cat, None))
            }
            Picked::Cached(cat, why) => Ok((cat, Some(why))),
        }
    } else {
        let path = Path::new(source);
        if path.is_dir() {
            Ok((load_dir(path)?, None))
        } else {
            let text =
                std::fs::read_to_string(path).with_context(|| format!("reading {source}"))?;
            Ok((parse_index(&text)?, None))
        }
    }
}

/// Largest catalog index (or signature) the launcher reads. The pezzotto.ai index is about
/// 90 KB (measured 07.12.2026).
pub const MAX_CATALOG: u64 = 16 << 20;
/// Longest time to read one catalog file, from the request to the last byte.
const CATALOG_DEADLINE: Duration = Duration::from_secs(60);

/// Which index to use after a fetch.
enum Picked {
    /// The fetched index: use it and store it in the cache.
    Fetched(Catalog),
    /// The cached index, and why the fetched one is not used.
    Cached(Catalog, String),
}

/// Choose between the fetched index and the cached one (text and signature). A fetched index
/// that does not verify is an error. When the fetch failed, the cache is used.
fn pick(
    fetched: &Result<(String, Option<String>)>,
    cached: Option<(String, Option<String>)>,
    verify: impl Fn(&str, Option<&str>) -> Result<SignatureStatus>,
) -> Result<Picked> {
    match fetched {
        Ok((text, sig)) => {
            let status = verify(text, sig.as_deref())?;
            let mut cat = parse_index(text)?;
            cat.signature = Some(status);
            // Only a cache that still verifies is a reference: after a key change, it is not.
            let reference = cached.and_then(|(text, sig)| {
                let status = verify(&text, sig.as_deref()).ok()?;
                let mut cat = parse_index(&text).ok()?;
                cat.signature = Some(status);
                Some(cat)
            });
            match reference {
                Some(old) if older(cat.generated.as_deref(), old.generated.as_deref()) => {
                    let why = format!(
                        "the catalog served is older (generated {}) than the cached one \
                         (generated {}); keeping the cached one",
                        cat.generated.as_deref().unwrap_or("?"),
                        old.generated.as_deref().unwrap_or("?"),
                    );
                    Ok(Picked::Cached(old, why))
                }
                _ => Ok(Picked::Fetched(cat)),
            }
        }
        Err(e) => {
            let (text, sig) =
                cached.ok_or_else(|| anyhow!("cannot fetch catalog ({e:#}) and no cached copy"))?;
            let status = verify(&text, sig.as_deref()).context("cached catalog")?;
            let mut cat = parse_index(&text)?;
            cat.signature = Some(status);
            Ok(Picked::Cached(cat, format!("{e:#}")))
        }
    }
}

/// True when an index generated at `new` must not replace one generated at `cached`. Dates
/// are `generated` fields, `YYYY-MM-DDTHH:MM:SSZ` (UTC) as build_index.py writes them.
fn older(new: Option<&str>, cached: Option<&str>) -> bool {
    match (
        new.filter(|d| is_timestamp(d)),
        cached.filter(|d| is_timestamp(d)),
    ) {
        (_, None) => false,
        (None, Some(_)) => true,
        // Same fixed-width format: the text order is the time order.
        (Some(new), Some(cached)) => new < cached,
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
fn is_timestamp(d: &str) -> bool {
    d.len() == 20
        && d.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            19 => b == b'Z',
            _ => b.is_ascii_digit(),
        })
}

fn fetch(url: &str) -> Result<String> {
    let deadline = Instant::now() + CATALOG_DEADLINE;
    let resp = crate::install::http()?
        .get(url)
        .send()?
        .error_for_status()?;
    read_capped(resp, MAX_CATALOG, deadline).with_context(|| format!("reading {url}"))
}

/// Read `r` as UTF-8 text. Refuses more than `max` bytes, and a read that ends after `deadline`.
fn read_capped(r: impl Read, max: u64, deadline: Instant) -> Result<String> {
    let mut r = r.take(max + 1);
    let mut bytes = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if Instant::now() > deadline {
            bail!("took longer than {}s", CATALOG_DEADLINE.as_secs());
        }
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() as u64 > max {
            bail!("larger than {max} bytes");
        }
    }
    Ok(String::from_utf8(bytes)?)
}

/// Fetch the index and its detached minisign signature (`<url>.minisig`). A missing signature
/// is only tolerated when signature checking is disabled.
fn fetch_signed(url: &str) -> Result<(String, Option<String>)> {
    let text = fetch(url)?;
    let sig = match fetch(&format!("{url}.minisig")) {
        Ok(s) => Some(s),
        Err(_) if unsigned_allowed() => None,
        Err(e) => return Err(e.context("fetching the catalog signature (index.json.minisig)")),
    };
    Ok((text, sig))
}

fn unsigned_allowed() -> bool {
    std::env::var_os("RUBIGO_UNSIGNED_CATALOG").is_some_and(|v| v == "1")
}

/// Check the index against its minisign signature. Fails closed: a missing signature, a
/// different key or a modified index are all errors, unless RUBIGO_UNSIGNED_CATALOG=1.
/// RUBIGO_CATALOG_KEY replaces the built-in public key, for a catalog you sign yourself.
fn verify(text: &str, sig: Option<&str>) -> Result<SignatureStatus> {
    if unsigned_allowed() {
        return Ok(SignatureStatus::Skipped);
    }
    let key_b64 =
        std::env::var("RUBIGO_CATALOG_KEY").unwrap_or_else(|_| CATALOG_PUBLIC_KEY.to_string());
    verify_with_key(text, sig, &key_b64)
}

/// The signature check itself, without the environment: `key_b64` is the minisign public key.
fn verify_with_key(text: &str, sig: Option<&str>, key_b64: &str) -> Result<SignatureStatus> {
    let sig = sig.ok_or_else(|| anyhow!("the catalog has no signature (index.json.minisig)"))?;
    let key = minisign_verify::PublicKey::from_base64(key_b64.trim())
        .map_err(|e| anyhow!("bad catalog public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(sig)
        .map_err(|e| anyhow!("bad catalog signature: {e}"))?;
    key.verify(text.as_bytes(), &sig, false).map_err(|e| {
        anyhow!("the catalog signature does not verify ({e}); refusing to use this catalog")
    })?;
    Ok(SignatureStatus::Verified)
}

fn parse_index(text: &str) -> Result<Catalog> {
    let cat: Catalog = serde_json::from_str(text).context("parsing catalog index")?;
    if cat.schema_version != SCHEMA_VERSION {
        bail!(
            "catalog schema_version {} is not supported (expected {SCHEMA_VERSION}); update Rubigo",
            cat.schema_version
        );
    }
    Ok(cat)
}

fn load_dir(dir: &Path) -> Result<Catalog> {
    #[derive(Deserialize)]
    struct Topics {
        topics: Vec<Topic>,
    }
    let topics: Topics = serde_json::from_str(
        &std::fs::read_to_string(dir.join("topics.json")).context("reading topics.json")?,
    )?;
    let mut apps = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(dir.join("apps"))
        .context("reading apps/")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    entries.sort();
    for p in entries {
        let app: App = serde_json::from_str(&std::fs::read_to_string(&p)?)
            .with_context(|| format!("parsing {}", p.display()))?;
        apps.push(app);
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    Ok(Catalog {
        schema_version: SCHEMA_VERSION,
        generated: None,
        topics: topics.topics,
        apps,
        rubigo: None,
        signature: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(generated: Option<&str>) -> String {
        let g = generated.map_or("null".to_string(), |g| format!("{g:?}"));
        format!(r#"{{"schema_version":1,"generated":{g},"topics":[],"apps":[]}}"#)
    }

    /// Stands for the signature check: "good" verifies, anything else does not.
    fn check(_: &str, sig: Option<&str>) -> Result<SignatureStatus> {
        match sig {
            Some("good") => Ok(SignatureStatus::Verified),
            _ => bail!("bad signature"),
        }
    }

    fn fetched(generated: Option<&str>) -> Result<(String, Option<String>)> {
        Ok((index(generated), Some("good".into())))
    }

    fn cached(generated: Option<&str>) -> Option<(String, Option<String>)> {
        Some((index(generated), Some("good".into())))
    }

    const OLD: &str = "2026-11-02T12:03:20Z";
    const NEW: &str = "2026-12-11T08:00:00Z";

    #[test]
    fn release_label_drops_the_prefix_of_the_tag() {
        for (tag, label) in [
            ("v0.27.0", "0.27.0"),
            ("Audacity-4.0.2", "4.0.2"),
            ("5.3", "5.3"),
            ("stable", "stable"),
        ] {
            let rel: Release = serde_json::from_value(serde_json::json!({
                "version": tag, "date": "2026-12-26", "notes": "x"
            }))
            .unwrap();
            assert_eq!(rel.label(), label);
            assert!(!rel.truncated && rel.url.is_none());
        }
    }

    #[test]
    fn pick_refuses_an_index_older_than_the_cache_and_keeps_the_cache() {
        match pick(&fetched(Some(OLD)), cached(Some(NEW)), check).unwrap() {
            Picked::Cached(cat, why) => {
                assert_eq!(cat.generated.as_deref(), Some(NEW));
                assert!(why.contains("older"), "{why}");
            }
            Picked::Fetched(_) => panic!("an older index replaced the cache"),
        }
    }

    #[test]
    fn pick_refuses_an_undated_index_when_the_cache_is_dated() {
        assert!(matches!(
            pick(&fetched(None), cached(Some(NEW)), check).unwrap(),
            Picked::Cached(..)
        ));
    }

    #[test]
    fn pick_accepts_a_newer_or_same_index() {
        for g in [NEW, OLD] {
            match pick(&fetched(Some(g)), cached(Some(OLD)), check).unwrap() {
                Picked::Fetched(cat) => assert_eq!(cat.generated.as_deref(), Some(g)),
                Picked::Cached(_, why) => panic!("{g}: {why}"),
            }
        }
    }

    #[test]
    fn pick_accepts_any_index_on_first_load() {
        for g in [Some(OLD), None] {
            assert!(matches!(
                pick(&fetched(g), None, check).unwrap(),
                Picked::Fetched(_)
            ));
        }
    }

    /// A cache signed with another key (after a key change) is not a reference.
    #[test]
    fn pick_ignores_a_cache_that_does_not_verify() {
        let cache = Some((index(Some(NEW)), Some("other key".into())));
        assert!(matches!(
            pick(&fetched(Some(OLD)), cache, check).unwrap(),
            Picked::Fetched(_)
        ));
    }

    #[test]
    fn pick_refuses_a_fetched_index_that_does_not_verify() {
        let bad = Ok((index(Some(NEW)), Some("other key".into())));
        assert!(pick(&bad, cached(Some(OLD)), check).is_err());
    }

    #[test]
    fn pick_uses_the_cache_when_the_fetch_fails() {
        match pick(&Err(anyhow!("offline")), cached(Some(OLD)), check).unwrap() {
            Picked::Cached(cat, why) => {
                assert_eq!(cat.generated.as_deref(), Some(OLD));
                assert!(why.contains("offline"), "{why}");
            }
            Picked::Fetched(_) => panic!("nothing was fetched"),
        }
        assert!(pick(&Err(anyhow!("offline")), None, check).is_err());
    }

    #[test]
    fn older_compares_generated_dates() {
        assert!(older(Some(OLD), Some(NEW)));
        assert!(!older(Some(NEW), Some(OLD)));
        assert!(!older(Some(NEW), Some(NEW)));
        assert!(older(Some("2026-12-11T07:59:59Z"), Some(NEW)));
    }

    #[test]
    fn older_treats_a_missing_or_malformed_date() {
        // No reference in the cache: anything is accepted.
        assert!(!older(None, None));
        assert!(!older(Some(OLD), None));
        assert!(!older(Some(OLD), Some("garbage")));
        // A dated cache: an index without a valid date may not replace it.
        assert!(older(None, Some(NEW)));
        assert!(older(Some("garbage"), Some(NEW)));
        assert!(older(Some("9999-99-99"), Some(NEW)));
        assert!(older(Some("2026-12-11 08:00:00Z"), Some(NEW)));
        assert!(older(Some("2026-12-11T08:00:00+01:00"), Some(NEW)));
    }

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    #[test]
    fn read_capped_accepts_text_up_to_the_limit() {
        assert_eq!(
            read_capped(&b"0123456789"[..], 10, later()).unwrap(),
            "0123456789"
        );
    }

    #[test]
    fn read_capped_refuses_text_larger_than_the_limit() {
        assert!(read_capped(&b"0123456789A"[..], 10, later()).is_err());
        let big = vec![b'x'; MAX_CATALOG as usize + 1];
        assert!(read_capped(&big[..], MAX_CATALOG, later()).is_err());
    }

    #[test]
    fn read_capped_refuses_a_read_that_ends_after_the_deadline() {
        let past = Instant::now() - Duration::from_secs(1);
        assert!(read_capped(&b"{}"[..], 10, past).is_err());
    }

    const INDEX: &str = include_str!("../tests/fixtures/index.json");
    const SIG: &str = include_str!("../tests/fixtures/index.json.minisig");

    /// The base64 key line of a minisign public key file.
    fn key(file: &str) -> &str {
        file.lines().nth(1).unwrap().trim()
    }
    const KEY_A: &str = include_str!("../tests/fixtures/test-key-a.pub");
    const KEY_B: &str = include_str!("../tests/fixtures/test-key-b.pub");

    #[test]
    fn good_signature_is_verified() {
        let status = verify_with_key(INDEX, Some(SIG), key(KEY_A)).unwrap();
        assert!(matches!(status, SignatureStatus::Verified));
    }

    #[test]
    fn modified_index_is_refused() {
        let tampered = INDEX.replace("\"apps\":[]", "\"apps\":[ ]");
        assert_ne!(tampered, INDEX);
        assert!(verify_with_key(&tampered, Some(SIG), key(KEY_A)).is_err());
    }

    #[test]
    fn signature_from_another_key_is_refused() {
        assert!(verify_with_key(INDEX, Some(SIG), key(KEY_B)).is_err());
    }

    #[test]
    fn missing_signature_is_refused() {
        assert!(verify_with_key(INDEX, None, key(KEY_A)).is_err());
    }

    #[test]
    fn malformed_signature_is_refused() {
        assert!(verify_with_key(INDEX, Some("not a minisign signature"), key(KEY_A)).is_err());
        assert!(verify_with_key(INDEX, Some(""), key(KEY_A)).is_err());
    }

    #[test]
    fn malformed_key_is_refused() {
        assert!(verify_with_key(INDEX, Some(SIG), "not a key").is_err());
    }

    #[test]
    fn built_in_key_is_a_valid_minisign_key() {
        assert!(minisign_verify::PublicKey::from_base64(CATALOG_PUBLIC_KEY).is_ok());
    }

    #[test]
    fn fixture_index_parses() {
        let cat = parse_index(INDEX).unwrap();
        assert!(cat.apps.is_empty());
    }

    fn problem(json: serde_json::Value) -> Problem {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn a_problem_touches_only_the_versions_it_names() {
        let p = problem(serde_json::json!({
            "level": "broken", "platform": "windows", "from": "26300.10251", "before": "28000.1",
            "text": "x"
        }));
        for (version, touched) in [
            ((26200, 99999), false),
            ((26300, 9711), false),
            ((26300, 10250), false),
            ((26300, 10251), true),
            ((26300, 10253), true),
            ((26340, 1), true),
            ((28000, 0), true),
            ((28000, 1), false),
        ] {
            assert_eq!(p.touches("windows", Some(version)), touched, "{version:?}");
        }
        assert!(!p.touches("windows", None));
        assert!(!p.touches("linux", None));
    }

    #[test]
    fn a_problem_without_versions_touches_the_whole_system() {
        let p = problem(serde_json::json!({"platform": "linux", "text": "x"}));
        assert!(p.touches("linux", None) && !p.touches("windows", Some((26300, 1))));
        assert!(!p.broken());
    }

    /// The catalog can say more than this version of Rubigo understands.
    #[test]
    fn an_unknown_problem_does_not_break_the_catalog() {
        let p = problem(serde_json::json!({
            "level": "new", "platform": "haiku", "from": "soon", "text": "x", "more": [1]
        }));
        assert!(!p.broken() && !p.touches("windows", Some((26300, 1))));
        let unreadable = problem(serde_json::json!({
            "platform": "windows", "from": "11", "text": "x"
        }));
        assert!(!unreadable.touches("windows", Some((26300, 1))));
    }

    #[test]
    fn the_version_of_windows_is_readable_on_windows_only() {
        assert_eq!(this_windows().is_some(), cfg!(windows));
    }

    #[test]
    fn unknown_schema_version_is_refused() {
        let v2 = INDEX.replace("\"schema_version\":1", "\"schema_version\":2");
        assert!(parse_index(&v2).is_err());
    }
}
