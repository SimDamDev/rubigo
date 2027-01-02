//! Installing, removing and launching apps, and the record of what is installed.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::{App, Download, DownloadFormat, Installer, InstallerKind};
use crate::{found, paths, setup};

pub enum Event {
    Log(String),
    /// Fraction done, when known.
    Progress(Option<f32>),
    /// Rubigo waits for a setup program. Once this is set, it goes on without it.
    #[cfg_attr(not(windows), allow(dead_code))]
    Waiting(Arc<AtomicBool>),
}

pub type Report<'a> = &'a (dyn Fn(Event) + Sync);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installed {
    pub method: String,
    pub installer: Installer,
    #[serde(default)]
    pub version: Option<String>,
    /// argv for the Launch button; empty when the app can't be launched from here.
    #[serde(default)]
    pub run: Vec<String>,
    #[serde(default)]
    pub dir: Option<PathBuf>,
    /// The files Rubigo unpacked in `dir`, relative to it, with `/`. An update carries over
    /// every other file it finds there: the app or the user made it.
    #[serde(default)]
    pub files: Vec<String>,
    /// The newer version winget has for this app. Asked again each time, so never saved.
    #[serde(skip)]
    pub offered: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Db {
    pub apps: BTreeMap<String, Installed>,
}

impl Db {
    fn path() -> PathBuf {
        paths::data_dir().join("installed.json")
    }

    pub fn load() -> Self {
        Self::read(&Self::path())
    }

    fn save(&self) -> Result<()> {
        std::fs::create_dir_all(paths::data_dir())?;
        self.write(&Self::path())
    }

    /// Read the list again: another Rubigo may have changed it. What was read before stays when
    /// there is no list, or a damaged one.
    pub fn refresh(&mut self) {
        if let Some(db) = Self::whole(&Self::path()) {
            *self = db;
        }
    }

    /// Change the list as it is on disk now, not as it was when it was last read.
    pub fn change(&mut self, edit: impl FnOnce(&mut BTreeMap<String, Installed>)) -> Result<()> {
        self.refresh();
        edit(&mut self.apps);
        self.save()
    }

    fn read(path: &Path) -> Self {
        Self::whole(path).unwrap_or_default()
    }

    fn whole(path: &Path) -> Option<Self> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// Through a file next to it, so that a write that stops halfway leaves the old list whole.
    fn write(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

/// Longest wait for the server: for the response headers, then for each read of the body.
/// A blocking reqwest client applies its timeout to each of these steps, not to the whole
/// download, so a large file on a slow but live connection still completes.
const IDLE: Duration = Duration::from_secs(60);

/// Largest file the launcher downloads itself.
pub const MAX_DOWNLOAD: u64 = 4 << 30;

pub fn http() -> Result<reqwest::blocking::Client> {
    client(IDLE)
}

fn client(idle: Duration) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(concat!("rubigo/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .timeout(idle)
        .redirect(reqwest::redirect::Policy::custom(|a| {
            let from = a.previous().last().cloned();
            if a.previous().len() > 10 {
                a.error("too many redirects")
            } else if from.is_some_and(|from| !redirect_allowed(&from, a.url())) {
                a.error("redirect from https to an address that is not https")
            } else {
                a.follow()
            }
        }))
        .build()?)
}

/// A file the launcher downloads itself must come over https.
fn download_url_allowed(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.scheme() == "https")
}

/// A redirect may not leave https: that would let anyone on the network change the file.
fn redirect_allowed(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.scheme() != "https" || to.scheme() == "https"
}

/// Refuse a download that the server announces as larger than `max`, before reading it.
fn check_announced(len: Option<u64>, max: u64) -> Result<()> {
    match len {
        Some(len) if len > max => bail!("the server announces {len} bytes, more than {max}"),
        _ => Ok(()),
    }
}

/// Copy `body` to `out` and return its SHA-256 (hex). Refuses a body larger than `max`.
fn save_body(
    body: &mut impl Read,
    out: &mut impl Write,
    max: u64,
    total: Option<u64>,
    report: Report,
) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done: u64 = 0;
    loop {
        let n = body.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if done + n as u64 > max {
            bail!("the file is larger than {max} bytes");
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        done += n as u64;
        report(Event::Progress(total.map(|t| done as f32 / t as f32)));
    }
    out.flush()?;
    Ok(hex::encode(hasher.finalize()))
}

static STRICT: AtomicBool = AtomicBool::new(false);

/// Strict mode (`--strict` or RUBIGO_STRICT=1): only install downloads whose exact
/// file and SHA-256 are pinned in the signed catalog; never resolve "latest" at install time.
/// Package managers (flatpak, winget, brew) are not affected: they verify their own packages.
pub fn strict() -> bool {
    STRICT.load(Ordering::Relaxed) || std::env::var_os("RUBIGO_STRICT").is_some_and(|v| v == "1")
}

pub fn set_strict(on: bool) {
    STRICT.store(on, Ordering::Relaxed);
}

/// Which of flatpak, winget and brew are on PATH; looked up once, since the UI asks every frame.
static TOOLS: Mutex<Option<[bool; 3]>> = Mutex::new(None);

/// Look the package managers up again (after the user may have installed one).
pub fn refresh_tools() {
    *TOOLS.lock().unwrap() = None;
}

/// Is the tool needed by this installer kind present on this machine?
pub fn tool_available(kind: &InstallerKind) -> bool {
    let tools = *TOOLS
        .lock()
        .unwrap()
        .get_or_insert_with(|| ["flatpak", "winget", "brew"].map(|t| paths::which(t).is_some()));
    match kind {
        InstallerKind::Flatpak { .. } => tools[0],
        InstallerKind::Winget { .. } => tools[1],
        InstallerKind::Homebrew { .. } => tools[2],
        InstallerKind::Download(_) => true,
    }
}

/// Installers usable on this machine, in catalog preference order.
pub fn candidates(app: &App) -> Vec<&Installer> {
    app.installers
        .iter()
        .filter(|i| i.matches_host() && tool_available(&i.kind))
        .collect()
}

/// Installers for this platform that need a tool that isn't installed (to tell the user what's missing).
pub fn missing_tools(app: &App) -> Vec<&'static str> {
    let mut out = Vec::new();
    for i in app
        .installers
        .iter()
        .filter(|i| i.matches_host() && !tool_available(&i.kind))
    {
        let tool = match i.kind {
            InstallerKind::Flatpak { .. } => "flatpak",
            InstallerKind::Winget { .. } => "winget",
            InstallerKind::Homebrew { .. } => "brew",
            InstallerKind::Download(_) => continue,
        };
        if !out.contains(&tool) {
            out.push(tool);
        }
    }
    out
}

/// The installer that updates `rec`, when the catalog pins a newer version than the installed
/// one. It has the format of the installed one, so an update never leaves two copies behind.
/// For a winget app the catalog knows no version: winget says whether there is a newer one.
/// Flatpak and Homebrew apps are never listed: those tools update them.
pub fn update_for<'a>(app: &'a App, rec: &Installed) -> Option<&'a Installer> {
    if let InstallerKind::Winget { package } = &rec.installer.kind {
        rec.offered.as_ref()?;
        return candidates(app)
            .into_iter()
            .find(|i| matches!(&i.kind, InstallerKind::Winget { package: p } if p == package));
    }
    let InstallerKind::Download(old) = &rec.installer.kind else {
        return None;
    };
    candidates(app).into_iter().find(|i| match &i.kind {
        InstallerKind::Download(new) => {
            new.format == old.format
                && new.url.is_some()
                && matches!((&new.version, &rec.version), (Some(n), Some(o)) if newer(n, o))
        }
        _ => false,
    })
}

/// The version that `inst`, the update found for `rec`, brings.
pub fn new_version<'a>(inst: &'a Installer, rec: &'a Installed) -> &'a str {
    match &inst.kind {
        InstallerKind::Download(dl) => dl.version.as_deref().unwrap_or_default(),
        InstallerKind::Winget { .. } => rec.offered.as_deref().unwrap_or_default(),
        _ => "",
    }
}

/// "artcraft-v0.41.1-rc2" -> [0, 41, 1] and "-rc2"
fn numbers(v: &str) -> Option<(Vec<u64>, &str)> {
    let v = &v[v.find(|c: char| c.is_ascii_digit())?..];
    let end = v
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(v.len());
    let mut nums = v[..end]
        .trim_end_matches('.')
        .split('.')
        .map(|n| n.parse().ok())
        .collect::<Option<Vec<u64>>>()?;
    while nums.last() == Some(&0) {
        nums.pop();
    }
    Some((nums, &v[end..]))
}

/// Can `listed`, from the list of Windows, be `version`? Many setups leave out the last number:
/// "5.0.2" is "5.0.2.5423". Less than three numbers say too little.
fn stands_for(listed: &str, version: &str) -> bool {
    match (numbers(listed), numbers(version)) {
        (Some((listed, a)), Some((version, b))) => {
            a == b && (listed == version || listed.len() >= 3 && version.starts_with(&listed))
        }
        _ => false,
    }
}

/// The version that `rec` has now, when its setup program ended after Rubigo stopped looking:
/// `listed`, what Windows says, is the one of the catalog and not the one of the record.
pub fn finished_since(app: &App, rec: &Installed, listed: &str) -> Option<String> {
    let new = new_version(update_for(app, rec)?, rec);
    let old = rec.version.as_deref()?;
    (has_own_setup(rec) && stands_for(listed, new) && !stands_for(listed, old))
        .then(|| new.to_owned())
}

/// Is version `new` later than `old`? False when the two cannot be compared: no update is
/// better than a downgrade.
pub fn newer(new: &str, old: &str) -> bool {
    let (Some((new, new_tail)), Some((old, old_tail))) = (numbers(new), numbers(old)) else {
        return false;
    };
    match new.cmp(&old) {
        std::cmp::Ordering::Equal => new_tail.is_empty() && old_tail.starts_with('-'),
        order => order.is_gt(),
    }
}

/// Try the installers in order until one succeeds, until the user says no, or until one may still
/// be at work.
pub fn first_that_works(
    installers: &[&Installer],
    report: Report,
    mut run: impl FnMut(&Installer) -> Result<Installed>,
) -> Result<Installed> {
    let mut last = anyhow!("no installer for this platform");
    for inst in installers {
        match run(inst) {
            Ok(rec) => return Ok(rec),
            Err(e) => {
                report(Event::Log(format!("Failed: {e:#}")));
                if e.is::<setup::Stopped>() || e.is::<setup::Unsure>() {
                    return Err(e);
                }
                last = e;
            }
        }
    }
    Err(last)
}

/// Install `app`. `previous` is the record of the installed version, for an update.
pub fn install(
    app: &App,
    inst: &Installer,
    previous: Option<&Installed>,
    report: Report,
) -> Result<Installed> {
    report(Event::Log(format!(
        "Installing {} via {}",
        app.name,
        inst.kind.label()
    )));
    let mut rec = Installed {
        method: inst.kind.label(),
        installer: inst.clone(),
        version: None,
        run: Vec::new(),
        dir: None,
        files: Vec::new(),
        offered: None,
    };
    match &inst.kind {
        InstallerKind::Flatpak {
            flatpak_ref,
            remote,
        } => {
            if remote == "flathub" {
                run_cmd(
                    &[
                        "flatpak",
                        "remote-add",
                        "--user",
                        "--if-not-exists",
                        "flathub",
                        "https://dl.flathub.org/repo/flathub.flatpakrepo",
                    ],
                    report,
                )?;
            }
            run_cmd(
                &[
                    "flatpak",
                    "install",
                    "--user",
                    "-y",
                    "--noninteractive",
                    remote,
                    flatpak_ref,
                ],
                report,
            )?;
            rec.run = vec!["flatpak".into(), "run".into(), flatpak_ref.clone()];
        }
        InstallerKind::Winget { package } => {
            let argv = [
                "winget",
                "install",
                "--id",
                package,
                "--exact",
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
                "--disable-interactivity",
            ];
            let pause = Duration::from_secs(10);
            let refused = AtomicBool::new(false);
            let watch = |ev: Event| {
                if matches!(&ev, Event::Log(line) if setup::refused(line)) {
                    refused.store(true, Ordering::Relaxed);
                }
                report(ev);
            };
            let code = setup::when_free(setup::WINGET_BUSY, pause, report, || {
                Ok(run_status(&argv, &watch)?.code())
            })?;
            setup::winget_result(code, refused.into_inner())?;
            forget_offer(package);
        }
        InstallerKind::Homebrew { package, cask } => {
            let mut args = vec!["brew", "install"];
            if *cask {
                args.push("--cask");
            }
            args.push(package);
            run_cmd(&args, report)?;
            if *cask && cfg!(target_os = "macos") {
                rec.run = vec!["open".into(), "-a".into(), app.name.clone()];
            } else if !cask {
                rec.run = vec![package.clone()];
            }
        }
        InstallerKind::Download(dl) => install_download(app, dl, previous, &mut rec, report)?,
    }
    if !inst.run.is_empty() {
        rec.run = expand_run(&inst.run, rec.dir.as_deref());
    }
    report(Event::Log(format!("{} installed", app.name)));
    Ok(rec)
}

pub fn uninstall(id: &str, rec: &Installed, report: Report) -> Result<()> {
    match &rec.installer.kind {
        InstallerKind::Flatpak { flatpak_ref, .. } => {
            run_cmd(&["flatpak", "uninstall", "--user", "-y", "--noninteractive", flatpak_ref], report)?
        }
        InstallerKind::Winget { package } => {
            uninstall_winget(package, Duration::from_secs(3), report)?
        }
        InstallerKind::Homebrew { package, cask } => {
            let mut args = vec!["brew", "uninstall"];
            if *cask {
                args.push("--cask");
            }
            args.push(package);
            run_cmd(&args, report)?
        }
        InstallerKind::Download(dl) if dl.format == DownloadFormat::Installer => match &rec.dir {
            // A .app copied out of a DMG (macOS): removing the bundle uninstalls it.
            Some(app) if app.extension().is_some_and(|e| e == "app") => {
                if app.exists() {
                    std::fs::remove_dir_all(app).with_context(|| format!("removing {}", app.display()))?;
                }
                report(Event::Log(format!("Removed {}", app.display())));
            }
            _ => report(Event::Log(
                "This app was installed by its own installer: remove it with your system's uninstaller. \
                 Forgetting it here."
                    .into(),
            )),
        },
        InstallerKind::Download(_) => {
            let dir = paths::app_dir(id)?;
            if dir.exists() {
                std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
            }
            report(Event::Log(format!("Removed {}", dir.display())));
        }
    }
    Ok(())
}

/// `pause`: the time between two questions to winget about what is still there.
fn uninstall_winget(package: &str, pause: Duration, report: Report) -> Result<()> {
    run_cmd(
        &[
            "winget",
            "uninstall",
            "--id",
            package,
            "--exact",
            "--silent",
            "--disable-interactivity",
        ],
        report,
    )?;
    // winget trusts the exit code of the app's own uninstaller, and some return 0 without
    // doing anything when they lack administrator rights. Others go on after returning.
    if !gone(|| winget_has(package), 10, pause) {
        bail!(
            "the app is still installed: its uninstaller probably needs administrator rights. \
             Remove it in Windows Settings > Apps > Installed apps"
        );
    }
    forget_offer(package);
    Ok(())
}

/// Was this app put in place by its own setup program? Rubigo cannot remove such a copy.
pub fn has_own_setup(rec: &Installed) -> bool {
    rec.dir.is_none()
        && matches!(&rec.installer.kind, InstallerKind::Download(d) if d.format == DownloadFormat::Installer)
}

/// The last answer of winget to "which programs have a newer version": the words of each line.
static OFFERS: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());

/// Ask winget which programs of this computer have a newer version. It takes a few seconds.
/// Without a usable answer the previous one stays.
pub fn refresh_offers() {
    if cfg!(windows)
        && paths::which("winget").is_some()
        && let Some(answer) = ask_offers(Duration::from_secs(90))
    {
        *OFFERS.lock().unwrap() = words_of(&answer);
    }
}

fn ask_offers(patience: Duration) -> Option<String> {
    // APPINSTALLER_CLI_ERROR_NO_APPLICATIONS_FOUND
    const NOTHING: i32 = 0x8A15_0014_u32 as i32;
    let mut cmd = Command::new("winget");
    cmd.args(["list", "--upgrade-available", "--source", "winget"])
        .args(["--accept-source-agreements", "--disable-interactivity"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if start.elapsed() > patience {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let out = reader.join().ok()?.ok()?;
    match status.code()? {
        0 => Some(String::from_utf8_lossy(&out).into_owned()),
        NOTHING => Some(String::new()),
        _ => None,
    }
}

fn words_of(answer: &str) -> Vec<Vec<String>> {
    answer
        .lines()
        .map(|l| l.split_whitespace().map(str::to_owned).collect())
        .collect()
}

/// A line is "name, id, installed version, available version". The titles are in the language of
/// Windows and the name holds spaces, so the id is what the line is read from.
fn offer(lines: &[Vec<String>], package: &str) -> Option<String> {
    lines.iter().find_map(|words| {
        let id = words.iter().rposition(|w| w == package)?;
        // "< 2.0" is what winget says when it only knows that the installed one is older.
        let rest: Vec<&str> = words[id + 1..].iter().map(String::as_str).collect();
        let (installed, available) = match rest[..] {
            [installed, available] | ["<", installed, available] => (installed, available),
            _ => return None,
        };
        newer(available, installed).then(|| available.to_owned())
    })
}

/// Note in each winget app of `db` the newer version that winget has.
pub fn add_offers(db: &mut Db) {
    let lines = OFFERS.lock().unwrap();
    for rec in db.apps.values_mut() {
        if let InstallerKind::Winget { package } = &rec.installer.kind {
            rec.offered = offer(&lines, package);
        }
    }
}

/// The app was just updated or removed: the last answer of winget is out of date for it.
fn forget_offer(package: &str) {
    OFFERS
        .lock()
        .unwrap()
        .retain(|words| !words.iter().any(|w| w == package));
}

/// Does winget still list this package? `None` when winget gives no usable answer.
fn winget_has(package: &str) -> Option<bool> {
    let mut cmd = Command::new("winget");
    cmd.args(["list", "--id", package, "--exact"])
        .args(["--accept-source-agreements", "--disable-interactivity"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console(&mut cmd);
    winget_found(cmd.status().ok()?.code()?)
}

/// What the exit code of `winget list --id` says of the package.
fn winget_found(code: i32) -> Option<bool> {
    // APPINSTALLER_CLI_ERROR_NO_APPLICATIONS_FOUND
    const NOT_FOUND: i32 = 0x8A15_0014_u32 as i32;
    match code {
        0 => Some(true),
        NOT_FOUND => Some(false),
        _ => None,
    }
}

/// Ask `present` up to `tries` times until the app is seen to be gone. No answer counts as
/// still there: never announce a removal that was not seen.
fn gone(mut present: impl FnMut() -> Option<bool>, tries: u32, wait: Duration) -> bool {
    for i in 0..tries {
        if i > 0 {
            std::thread::sleep(wait);
        }
        if present() == Some(false) {
            return true;
        }
    }
    false
}

/// Keep Windows from flashing a console window for a background command.
pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// The launch argv from a catalog `run` entry: `{dir}` becomes the install directory (or
/// nothing when there is none). Each element stays one argument: no shell ever sees it.
fn expand_run(run: &[String], dir: Option<&Path>) -> Vec<String> {
    let dir = dir.map(|d| d.display().to_string()).unwrap_or_default();
    run.iter().map(|a| a.replace("{dir}", &dir)).collect()
}

pub fn launch(rec: &Installed) -> Result<()> {
    let (prog, args) = rec
        .run
        .split_first()
        .ok_or_else(|| anyhow!("no launch command known for this app"))?;
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = &rec.dir {
        cmd.current_dir(dir);
    }
    cmd.spawn().with_context(|| format!("starting {prog}"))?;
    Ok(())
}

/// Run a command to completion, streaming its output lines to `report`.
fn run_cmd(argv: &[&str], report: Report) -> Result<()> {
    let status = run_status(argv, report)?;
    if !status.success() {
        bail!("{} failed ({status})", argv[0]);
    }
    Ok(())
}

fn run_status(argv: &[&str], report: Report) -> Result<ExitStatus> {
    report(Event::Log(format!("$ {}", argv.join(" "))));
    report(Event::Progress(None));
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {}", argv[0]))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    std::thread::scope(|s| {
        s.spawn(|| stream_lines(stderr, report));
        stream_lines(stdout, report);
    });
    Ok(child.wait()?)
}

fn stream_lines(r: impl Read, report: Report) {
    // Progress output uses \r; treat it as a line break so the log stays readable.
    let mut buf = Vec::new();
    let mut reader = BufReader::new(r);
    let mut byte = [0u8; 1];
    while reader.read(&mut byte).map(|n| n == 1).unwrap_or(false) {
        if byte[0] == b'\n' || byte[0] == b'\r' {
            let line = String::from_utf8_lossy(&buf).trim().to_string();
            if !line.is_empty() {
                report(Event::Log(line));
            }
            buf.clear();
        } else {
            buf.push(byte[0]);
        }
    }
    let line = String::from_utf8_lossy(&buf).trim().to_string();
    if !line.is_empty() {
        report(Event::Log(line));
    }
    let _ = reader.fill_buf();
}

struct Resolved {
    url: String,
    file_name: String,
    sha256: Option<String>,
    version: Option<String>,
    /// The file and hash come from the catalog (true) or from GitHub at install time (false).
    pinned: bool,
}

fn resolve(dl: &Download, report: Report) -> Result<Resolved> {
    if let Some(url) = &dl.url {
        if !download_url_allowed(url) {
            bail!("the catalog pins {url:?}, which is not an https address");
        }
        if dl.sha256.is_none() {
            bail!("the catalog pins {url:?} without a SHA-256, so the file cannot be checked");
        }
        let file_name = url
            .rsplit('/')
            .next()
            .unwrap_or("download")
            .split('?')
            .next()
            .unwrap()
            .to_string();
        return Ok(Resolved {
            url: url.clone(),
            file_name,
            sha256: dl.sha256.clone(),
            version: dl.version.clone(),
            pinned: true,
        });
    }
    if strict() {
        bail!(
            "strict mode: this download is not pinned in the catalog (no exact file and SHA-256), \
             so the latest release will not be resolved at install time"
        );
    }
    let gh = dl
        .github
        .as_ref()
        .ok_or_else(|| anyhow!("download installer has neither url nor github"))?;
    report(Event::Log(format!(
        "Looking up latest release of {}",
        gh.repo
    )));

    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        #[serde(default)]
        digest: Option<String>,
    }
    let mut req = http()?
        .get(format!(
            "https://api.github.com/repos/{}/releases/latest",
            gh.repo
        ))
        .header("Accept", "application/vnd.github+json");
    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        req = req.bearer_auth(token);
    }
    let rel: Release = req.send()?.error_for_status()?.json()?;
    let re = regex::Regex::new(&gh.asset).context("asset pattern")?;
    let asset = rel
        .assets
        .into_iter()
        .find(|a| re.is_match(&a.name))
        .ok_or_else(|| {
            anyhow!(
                "release {} of {} has no asset matching {}",
                rel.tag_name,
                gh.repo,
                gh.asset
            )
        })?;
    if !download_url_allowed(&asset.browser_download_url) {
        bail!(
            "GitHub gives {:?}, which is not an https address",
            asset.browser_download_url
        );
    }
    Ok(Resolved {
        url: asset.browser_download_url,
        file_name: asset.name,
        sha256: asset
            .digest
            .and_then(|d| d.strip_prefix("sha256:").map(str::to_string)),
        version: Some(rel.tag_name),
        pinned: false,
    })
}

/// Download a file whose SHA-256 is known to `dest`. A file that does not match is deleted.
pub fn download_pinned(url: &str, sha256: &str, dest: &Path, report: Report) -> Result<()> {
    download(&pinned_file(url, sha256, dest)?, dest, report)
}

/// The file at `url`, for `download` to check against `sha256`.
fn pinned_file(url: &str, sha256: &str, dest: &Path) -> Result<Resolved> {
    if !download_url_allowed(url) {
        bail!("{url:?} is not an https address");
    }
    Ok(Resolved {
        url: url.to_string(),
        file_name: dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        sha256: Some(sha256.to_string()),
        version: None,
        pinned: true,
    })
}

/// Download `url` to `dest`, verifying the SHA-256 when one is known.
fn download(res: &Resolved, dest: &Path, report: Report) -> Result<()> {
    report(Event::Log(format!("Downloading {}", res.url)));
    let mut resp = http()?.get(&res.url).send()?.error_for_status()?;
    let total = resp.content_length();
    check_announced(total, MAX_DOWNLOAD)
        .with_context(|| format!("downloading {}", res.file_name))?;
    let mut file =
        std::fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let got = match save_body(&mut resp, &mut file, MAX_DOWNLOAD, total, report) {
        Ok(got) => got,
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(dest);
            return Err(e.context(format!("downloading {}", res.file_name)));
        }
    };
    match &res.sha256 {
        Some(want) if !want.eq_ignore_ascii_case(&got) => {
            let _ = std::fs::remove_file(dest);
            bail!(
                "checksum mismatch for {}: expected {want}, got {got}",
                res.file_name
            );
        }
        Some(_) if res.pinned => report(Event::Log(format!("SHA-256 matches the catalog ({got})"))),
        Some(_) => report(Event::Log(format!(
            "SHA-256 matches what GitHub reports ({got}); not pinned in the catalog"
        ))),
        None => report(Event::Log(format!(
            "No checksum published; SHA-256 is {got}"
        ))),
    }
    Ok(())
}

/// A `.msi`, on Windows: nothing else can install it.
fn is_windows_package(file_name: &str) -> bool {
    cfg!(windows) && file_name.to_lowercase().ends_with(".msi")
}

fn install_download(
    app: &App,
    dl: &Download,
    previous: Option<&Installed>,
    rec: &mut Installed,
    report: Report,
) -> Result<()> {
    let res = resolve(dl, report)?;
    rec.version = res.version.clone();
    let file_name = safe_file_name(&res.file_name)?;

    if dl.format == DownloadFormat::Installer {
        // Without its wizard, a setup program can close the app without asking: unsaved work
        // would be lost.
        #[cfg(windows)]
        if let Some(previous) = previous {
            match crate::close::open_now(&previous.run) {
                Ok(None) => {}
                Ok(Some(what)) => bail!("{what}: close it, then update it again"),
                Err(e) => report(Event::Log(format!(
                    "Rubigo cannot tell whether the app is open: {e:#}"
                ))),
            }
        }
        let dir = paths::cache_dir().join("downloads");
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(file_name);
        download(&res, &file, report)?;
        if cfg!(target_os = "macos") && res.file_name.to_lowercase().ends_with(".dmg") {
            let app_path = install_dmg(&file, report)?;
            let _ = std::fs::remove_file(&file);
            rec.run = vec!["open".into(), app_path.display().to_string()];
            rec.dir = Some(app_path);
            return Ok(());
        }
        if is_windows_package(&res.file_name) {
            let everyone = found::for_everyone(&app.name, &app.developer);
            setup::install_msi(&file, everyone, report)?;
            let _ = std::fs::remove_file(&file);
            return Ok(());
        }
        #[cfg(windows)]
        if res.file_name.to_lowercase().ends_with(".exe") {
            let before = found::trace(app);
            let proof = || found::trace(app).since(&before);
            setup::run_exe(&file, previous.is_some(), &proof, report)?;
            let _ = std::fs::remove_file(&file);
            return Ok(());
        }
        report(Event::Log(
            "Opening the installer; follow its steps to finish".into(),
        ));
        open::that(&file).with_context(|| format!("opening {}", file.display()))?;
        return Ok(());
    }

    let final_dir = paths::app_dir(&app.id)?;
    let staging = staging_dir(&final_dir);
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    let downloaded = staging.join(file_name);
    download(&res, &downloaded, report)?;

    let exe_rel: PathBuf = match dl.format {
        DownloadFormat::Appimage | DownloadFormat::Binary => PathBuf::from(file_name),
        DownloadFormat::Archive => {
            report(Event::Log(format!("Extracting {}", res.file_name)));
            report(Event::Progress(None));
            let out = staging.join("x");
            extract(&downloaded, &out)?;
            std::fs::remove_file(&downloaded)?;
            let root = if dl.strip_root {
                single_subdir(&out)?.unwrap_or(out.clone())
            } else {
                out.clone()
            };
            // Move the extracted tree up so the staging dir is the app root.
            for entry in std::fs::read_dir(&root)? {
                let entry = entry?;
                std::fs::rename(entry.path(), staging.join(entry.file_name()))?;
            }
            std::fs::remove_dir_all(&out)?;
            safe_relative(
                dl.exec
                    .as_deref()
                    .ok_or_else(|| anyhow!("archive installer needs `exec`"))?,
            )?
        }
        DownloadFormat::Installer => unreachable!(),
    };
    prepare_exec(&staging, &exe_rel)?;

    rec.files = list_files(&staging)?;
    let shipped = previous.map(|p| p.files.as_slice()).unwrap_or_default();
    swap_in(&staging, &final_dir, shipped, report)?;
    rec.dir = Some(final_dir.clone());
    rec.run = vec![final_dir.join(exe_rel).display().to_string()];
    Ok(())
}

/// Put `staging` in the place of `final_dir`. The version in place is moved aside first and comes
/// back if anything fails. Files that are not in `shipped` (the list of what Rubigo unpacked) are
/// carried over, unless the new version has a file of that name. With an empty list nothing is
/// known about them, so the old directory is kept next to the new one.
fn swap_in(staging: &Path, final_dir: &Path, shipped: &[String], report: Report) -> Result<()> {
    if !final_dir.exists() {
        return Ok(std::fs::rename(staging, final_dir)?);
    }
    let old = sibling_dir(final_dir, "old");
    if old.exists() {
        std::fs::remove_dir_all(&old).with_context(|| format!("removing {}", old.display()))?;
    }
    // Windows refuses this while the app runs: nothing has changed yet.
    if let Err(e) = std::fs::rename(final_dir, &old) {
        let _ = std::fs::remove_dir_all(staging);
        return Err(anyhow!(e).context(crate::close::InUse));
    }
    if let Err(e) = std::fs::rename(staging, final_dir) {
        std::fs::rename(&old, final_dir).context("putting the previous version back")?;
        return Err(e.into());
    }
    let kept = if shipped.is_empty() {
        Err(anyhow!("the list of its files is not known"))
    } else {
        carry_over(&old, final_dir, shipped)
    };
    match kept {
        Ok(n) => {
            if n > 0 {
                report(Event::Log(format!(
                    "Files kept from the previous version: {n}"
                )));
            }
            let _ = std::fs::remove_dir_all(&old);
        }
        Err(e) => report(Event::Log(format!(
            "The previous version stays in {}: {e:#}",
            old.display()
        ))),
    }
    Ok(())
}

/// Move the files of `old` that Rubigo did not unpack to `new`. Returns how many.
fn carry_over(old: &Path, new: &Path, shipped: &[String]) -> Result<usize> {
    let shipped: std::collections::HashSet<&str> = shipped.iter().map(String::as_str).collect();
    let mut n = 0;
    for file in list_files(old)? {
        let dest = new.join(&file);
        if shipped.contains(file.as_str()) || dest.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(old.join(&file), &dest).with_context(|| format!("keeping {file}"))?;
        n += 1;
    }
    Ok(n)
}

/// Every file under `root`, relative to it, with `/`. Links are listed, not followed.
fn list_files(root: &Path) -> Result<Vec<String>> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type()?.is_dir() {
                walk(&entry.path(), &format!("{name}/"), out)?;
            } else {
                out.push(name);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// macOS: mount a DMG, copy the .app it contains to ~/Applications (no admin rights needed) and
/// unmount. Returns the installed bundle path.
fn install_dmg(dmg: &Path, report: Report) -> Result<PathBuf> {
    let mount = paths::cache_dir().join(format!("mnt-{}", std::process::id()));
    std::fs::create_dir_all(&mount)?;
    let mount_s = mount.display().to_string();
    let dmg_s = dmg.display().to_string();
    run_cmd(
        &[
            "hdiutil",
            "attach",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-mountpoint",
            &mount_s,
            &dmg_s,
        ],
        report,
    )?;
    let result = (|| {
        let src = std::fs::read_dir(&mount)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .ok_or_else(|| anyhow!("no .app found in {}", dmg.display()))?;
        let apps = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME not set"))?)
            .join("Applications");
        std::fs::create_dir_all(&apps)?;
        let dest = apps.join(src.file_name().unwrap());
        if dest.exists() {
            std::fs::remove_dir_all(&dest)
                .with_context(|| format!("replacing {}", dest.display()))?;
        }
        report(Event::Log(format!(
            "Copying {} to {}",
            src.display(),
            dest.display()
        )));
        run_cmd(
            &[
                "ditto",
                &src.display().to_string(),
                &dest.display().to_string(),
            ],
            report,
        )?;
        Ok(dest)
    })();
    let _ = run_cmd(&["hdiutil", "detach", "-force", &mount_s], report);
    let _ = std::fs::remove_dir(&mount);
    result
}

fn extract(archive: &Path, out: &Path) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let name = archive
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let f = std::fs::File::open(archive)?;
    if name.ends_with(".zip") {
        zip::ZipArchive::new(f)?.extract(out)?;
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        tar::Archive::new(flate2::read::GzDecoder::new(f)).unpack(out)?;
    } else {
        bail!("unsupported archive type: {name} (supported: .zip, .tar.gz)");
    }
    Ok(())
}

/// A downloaded file name, from a URL or a release asset: one plain file name, never a path.
fn safe_file_name(name: &str) -> Result<&str> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control);
    if bad {
        bail!("refusing the download file name {name:?}: it must be a plain file name");
    }
    Ok(name)
}

/// A path inside the install directory, from the catalog (`exec`): relative, `/`-separated,
/// with no `..`, no root and no drive. Anything else could point outside the app directory.
fn safe_relative(path: &str) -> Result<PathBuf> {
    use std::path::Component;
    let bad = path.is_empty()
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
    if bad {
        bail!("refusing the path {path:?}: it must stay inside the install directory");
    }
    Ok(PathBuf::from(path))
}

fn single_subdir(dir: &Path) -> Result<Option<PathBuf>> {
    let entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    Ok(match entries.as_slice() {
        [only] if only.file_type()?.is_dir() => Some(only.path()),
        _ => None,
    })
}

/// Where a download is unpacked before it replaces `final_dir`: `.<id>.staging`, next to it
/// (so the final rename stays on one disk). An app id never starts with a dot, so this name
/// can be neither another app's dir nor another app's staging dir.
fn staging_dir(final_dir: &Path) -> PathBuf {
    sibling_dir(final_dir, "staging")
}

fn sibling_dir(final_dir: &Path, suffix: &str) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(final_dir.file_name().unwrap_or_default());
    name.push(".");
    name.push(suffix);
    final_dir.with_file_name(name)
}

/// Check that `exe_rel` names a file in the app directory `root`, and make it executable.
/// Symlinks are followed, so the check is on the resolved path: it must stay inside `root`.
fn prepare_exec(root: &Path, exe_rel: &Path) -> Result<()> {
    let exe = root.join(exe_rel);
    if !exe.is_file() {
        bail!("{} not found in the downloaded files", exe_rel.display());
    }
    let real = exe.canonicalize()?;
    if !real.starts_with(root.canonicalize()?) {
        bail!(
            "{} points outside the app directory, to {}",
            exe_rel.display(),
            real.display()
        );
    }
    make_executable(&real)
}

fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(path)?.permissions();
        perm.set_mode(perm.mode() | 0o755);
        std::fs::set_permissions(path, perm)?;
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_report(_: Event) {}

    fn pinned(url: &str, sha256: Option<&str>) -> Download {
        Download {
            format: DownloadFormat::Binary,
            url: Some(url.into()),
            sha256: sha256.map(str::to_string),
            version: Some("1.0".into()),
            github: None,
            exec: None,
            strip_root: true,
        }
    }

    const SHA: &str = "84d89877f0d4041efb6bf91a16f0248f2fd573e6af05c19f96bedb9f882f7882";

    #[test]
    fn the_next_installer_starts_after_a_failure_but_not_after_a_no() {
        let app: App = serde_json::from_str(
            r#"{"id":"a","name":"A","summary":"","license":"MIT","homepage":"","source_code":"",
                "topics":[],"installers":[{"platform":"windows","kind":"winget","package":"a"},
                {"platform":"windows","kind":"winget","package":"b"}]}"#,
        )
        .unwrap();
        let all: Vec<_> = app.installers.iter().collect();
        let tries = |error: fn() -> anyhow::Error| {
            let mut n = 0;
            let result = first_that_works(&all, &|_| {}, |_| {
                n += 1;
                Err(error())
            });
            assert!(result.is_err());
            n
        };
        assert_eq!(tries(|| anyhow!("no such file")), 2);
        assert_eq!(tries(|| setup::Stopped("cancelled".into()).into()), 1);
        // The first one may still be at work.
        assert_eq!(tries(|| setup::Unsure("still open".into()).into()), 1);
    }

    #[test]
    fn only_a_msi_is_a_windows_package() {
        assert_eq!(is_windows_package("App-1.0.MSI"), cfg!(windows));
        assert!(!is_windows_package("App-1.0.exe"));
    }

    #[test]
    fn a_command_that_fails_is_an_error_with_its_words() {
        let sh = |script: &'static str| match cfg!(windows) {
            true => ["cmd", "/c", script],
            false => ["sh", "-c", script],
        };
        let lines = Mutex::new(Vec::new());
        let report = |ev: Event| {
            if let Event::Log(line) = ev {
                lines.lock().unwrap().push(line);
            }
        };
        assert!(run_cmd(&sh("exit 0"), &report).is_ok());
        assert!(run_cmd(&sh("exit 3"), &report).is_err());
        let status = run_status(&sh("echo why&& exit 3"), &report).unwrap();
        assert_eq!(status.code(), Some(3));
        assert!(lines.lock().unwrap().iter().any(|l| l == "why"));
    }

    #[cfg(windows)]
    #[test]
    fn a_setup_does_not_start_over_an_open_app() {
        let app: App = serde_json::from_str(
            r#"{"id":"a.b.C","name":"A","summary":"","license":"MIT","homepage":"","source_code":"",
                "topics":[],"installers":[{"platform":"windows","kind":"download",
                "format":"installer","url":"https://127.0.0.1:9/a.exe","version":"2.0",
                "sha256":"00"}]}"#,
        )
        .unwrap();
        let inst = &app.installers[0];
        let mut old = installed(inst.kind.clone(), Some("1.0"));
        // This test is a program that runs.
        old.run = vec![std::env::current_exe().unwrap().display().to_string()];
        let e = install(&app, inst, Some(&old), &|_| {}).unwrap_err();
        assert!(e.to_string().contains("the app is open"), "{e:#}");

        // Windows names only its shortcut in the Start menu.
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("A b.lnk").display().to_string();
        let make = "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:LINK); \
                    $s.TargetPath = $env:TARGET; $s.Save()";
        let made = Command::new("powershell")
            .args(["-NoProfile", "-Command", make])
            .env("LINK", &link)
            .env("TARGET", &old.run[0])
            .status();
        assert!(made.unwrap().success() && Path::new(&link).is_file());
        old.run = vec!["explorer.exe".into(), link];
        let e = install(&app, inst, Some(&old), &|_| {}).unwrap_err();
        assert!(e.to_string().contains("the app is open"), "{e:#}");
    }

    #[test]
    fn gone_waits_for_a_slow_uninstaller() {
        let mut answers = [Some(true), None, Some(false)].into_iter();
        assert!(gone(|| answers.next().unwrap(), 3, Duration::ZERO));
    }

    #[test]
    fn gone_is_false_while_the_app_is_listed_or_unknown() {
        assert!(!gone(|| Some(true), 3, Duration::ZERO));
        assert!(!gone(|| None, 3, Duration::ZERO));
    }

    #[test]
    fn download_url_allowed_accepts_https() {
        assert!(download_url_allowed("https://example.org/app.AppImage"));
        assert!(download_url_allowed("HTTPS://example.org/app.zip"));
    }

    #[test]
    fn download_url_allowed_refuses_everything_else() {
        for url in [
            "",
            "http://example.org/app.AppImage",
            "ftp://example.org/app.zip",
            "file:///etc/passwd",
            "example.org/app.zip",
            "/tmp/app.zip",
        ] {
            assert!(!download_url_allowed(url), "{url:?} must be refused");
        }
    }

    #[test]
    fn redirect_allowed_refuses_leaving_https() {
        let u = |s: &str| reqwest::Url::parse(s).unwrap();
        assert!(!redirect_allowed(
            &u("https://a.org/x"),
            &u("http://b.org/x")
        ));
        assert!(redirect_allowed(
            &u("https://a.org/x"),
            &u("https://b.org/x")
        ));
        assert!(redirect_allowed(
            &u("http://a.org/x"),
            &u("https://b.org/x")
        ));
    }

    /// A local server: `/loop` redirects to itself, `/a` redirects to `/b`, `/b` answers "ok".
    fn redirecting_server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let mut s = s.unwrap();
                let mut req = [0u8; 2048];
                let n = s.read(&mut req).unwrap_or(0);
                let line = String::from_utf8_lossy(&req[..n]);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let resp = match path.as_str() {
                    "/b" => "HTTP/1.1 200 OK
Content-Length: 2
Connection: close

ok"
                    .to_string(),
                    "/a" => "HTTP/1.1 302 Found
Location: /b
Content-Length: 0
Connection: close

"
                    .to_string(),
                    _ => "HTTP/1.1 302 Found
Location: /loop
Content-Length: 0
Connection: close

"
                    .to_string(),
                };
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn client_follows_a_redirect_and_stops_a_redirect_loop() {
        let base = redirecting_server();
        let c = client(Duration::from_secs(5)).unwrap();
        let body = c.get(format!("{base}/a")).send().unwrap().text().unwrap();
        assert_eq!(body, "ok");
        assert!(c.get(format!("{base}/loop")).send().is_err());
    }

    #[test]
    fn resolve_accepts_a_pinned_https_url_with_its_sha256() {
        let res = resolve(
            &pinned("https://example.org/dl/app.AppImage?x=1", Some(SHA)),
            &no_report,
        )
        .unwrap();
        assert_eq!(res.url, "https://example.org/dl/app.AppImage?x=1");
        assert_eq!(res.file_name, "app.AppImage");
        assert_eq!(res.sha256.as_deref(), Some(SHA));
        assert!(res.pinned);
    }

    #[test]
    fn resolve_refuses_a_pinned_http_url() {
        assert!(
            resolve(
                &pinned("http://example.org/app.AppImage", Some(SHA)),
                &no_report
            )
            .is_err()
        );
    }

    /// Decision of Simon, 10.12.2026 (#28): refused also outside strict mode.
    #[test]
    fn resolve_refuses_a_pinned_url_without_sha256() {
        assert!(
            resolve(
                &pinned("https://example.org/app.AppImage", None),
                &no_report
            )
            .is_err()
        );
    }

    /// A local server that sends the headers and 3 of the 10 announced bytes, then stays
    /// silent for `silent` while it keeps the connection open.
    fn stalling_server(silent: Duration) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = s.read(&mut req);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
            std::thread::sleep(silent);
        });
        format!("http://{addr}/")
    }

    #[test]
    fn client_gives_up_on_a_silent_server() {
        let url = stalling_server(Duration::from_secs(10));
        let start = std::time::Instant::now();
        let mut resp = client(Duration::from_secs(1))
            .unwrap()
            .get(&url)
            .send()
            .unwrap();
        let mut body = Vec::new();
        assert!(resp.read_to_end(&mut body).is_err());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waited {:?} for a silent server",
            start.elapsed()
        );
    }

    /// A local server that answers "0123456789" to everything. Its SHA-256 is `SHA`.
    fn file_server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let mut s = s.unwrap();
                let _ = s.read(&mut [0u8; 2048]);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
                );
            }
        });
        format!("http://{addr}/app.exe")
    }

    /// Download from `file_server`: the result, what is on disk afterwards, and the log.
    fn try_download(sha256: Option<&str>, pinned: bool) -> (Result<()>, Option<Vec<u8>>, String) {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("app.exe");
        let res = Resolved {
            url: file_server(),
            file_name: "app.exe".into(),
            sha256: sha256.map(str::to_owned),
            version: None,
            pinned,
        };
        let log = Mutex::new(String::new());
        let report = |e: Event| {
            if let Event::Log(line) = e {
                *log.lock().unwrap() += &line;
            }
        };
        let done = download(&res, &dest, &report);
        (done, std::fs::read(&dest).ok(), log.into_inner().unwrap())
    }

    #[test]
    fn download_keeps_the_expected_file() {
        for sha in [SHA.to_owned(), SHA.to_uppercase()] {
            let (done, file, log) = try_download(Some(&sha), true);
            done.unwrap();
            assert_eq!(file.as_deref(), Some(&b"0123456789"[..]));
            assert!(log.contains("matches the catalog"), "{log}");
        }
    }

    #[test]
    fn download_refuses_and_deletes_another_file() {
        for pinned in [true, false] {
            let (done, file, log) = try_download(Some(&"0".repeat(64)), pinned);
            let e = done.unwrap_err().to_string();
            assert!(e.contains("checksum mismatch"), "{e}");
            assert_eq!(file, None, "the refused file is still there");
            assert!(!log.contains("matches"), "{log}");
        }
    }

    /// Only a hash of the catalog may be called so.
    #[test]
    fn download_says_where_the_hash_comes_from() {
        let (done, _, log) = try_download(Some(SHA), false);
        assert!(done.is_ok() && log.contains("what GitHub reports"), "{log}");
        let (done, _, log) = try_download(None, false);
        assert!(done.is_ok() && log.contains("No checksum"), "{log}");
    }

    /// The setup program of Rubigo itself takes this way.
    #[test]
    fn download_pinned_checks_the_hash_it_was_given() {
        let file = pinned_file("https://example.org/x.exe", SHA, Path::new("d/y.exe")).unwrap();
        assert_eq!(file.url, "https://example.org/x.exe");
        assert_eq!(file.sha256.as_deref(), Some(SHA));
        assert_eq!(file.file_name, "y.exe");
        assert!(file.pinned);
    }

    #[test]
    fn download_pinned_refuses_a_good_file_without_https() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("setup.exe");
        let e = download_pinned(&file_server(), SHA, &dest, &no_report).unwrap_err();
        assert!(e.to_string().contains("not an https address"), "{e}");
        assert!(!dest.exists());
    }

    #[test]
    fn check_announced_refuses_a_file_larger_than_the_limit() {
        assert!(check_announced(Some(11), 10).is_err());
        assert!(check_announced(Some(MAX_DOWNLOAD + 1), MAX_DOWNLOAD).is_err());
    }

    #[test]
    fn check_announced_accepts_a_file_up_to_the_limit_or_of_unknown_size() {
        assert!(check_announced(Some(10), 10).is_ok());
        assert!(check_announced(Some(0), 10).is_ok());
        assert!(check_announced(None, 10).is_ok());
    }

    #[test]
    fn save_body_accepts_a_body_up_to_the_limit() {
        let mut out = Vec::new();
        let sha = save_body(&mut &b"0123456789"[..], &mut out, 10, None, &no_report).unwrap();
        assert_eq!(out, b"0123456789");
        assert_eq!(
            sha,
            "84d89877f0d4041efb6bf91a16f0248f2fd573e6af05c19f96bedb9f882f7882"
        );
    }

    #[test]
    fn save_body_refuses_a_body_larger_than_the_limit() {
        let mut out = Vec::new();
        assert!(save_body(&mut &b"0123456789A"[..], &mut out, 10, None, &no_report).is_err());
        assert!(
            out.len() <= 10,
            "wrote {} bytes past a limit of 10",
            out.len()
        );
    }

    #[test]
    fn save_body_counts_every_chunk_against_the_limit() {
        let mut body = (&b"01234"[..]).chain(&b"56789A"[..]);
        let mut out = Vec::new();
        assert!(save_body(&mut body, &mut out, 10, None, &no_report).is_err());
        assert!(
            out.len() <= 10,
            "wrote {} bytes past a limit of 10",
            out.len()
        );
    }

    #[test]
    fn save_body_reports_progress_up_to_one() {
        let seen = Mutex::new(Vec::new());
        let report = |e: Event| {
            if let Event::Progress(p) = e {
                seen.lock().unwrap().push(p);
            }
        };
        let mut body = (&b"01234"[..]).chain(&b"56789"[..]);
        save_body(&mut body, &mut Vec::new(), 10, Some(10), &report).unwrap();
        assert_eq!(*seen.lock().unwrap(), [Some(0.5), Some(1.0)]);
    }

    fn db_with(id: &str) -> Db {
        let rec = serde_json::json!({
            "method": "test", "version": "1.2", "run": ["a b", "--x"], "dir": "apps/x",
            "files": ["bin/x"],
            "installer": {"platform": "linux", "kind": "flatpak", "ref": id}
        });
        let mut db = Db::default();
        db.apps
            .insert(id.into(), serde_json::from_value(rec).unwrap());
        db
    }

    #[test]
    fn the_list_of_installed_apps_is_read_back_as_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("installed.json");
        assert!(Db::read(&file).apps.is_empty());
        db_with("org.example.One").write(&file).unwrap();
        // The second list replaces the first one.
        let db = db_with("org.example.Two");
        db.write(&file).unwrap();
        assert_eq!(format!("{:?}", Db::read(&file)), format!("{db:?}"));
        assert_eq!(list_files(dir.path()).unwrap(), ["installed.json"]);
    }

    #[test]
    fn a_damaged_list_is_read_as_empty_and_left_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("installed.json");
        db_with("org.example.One").write(&file).unwrap();
        let whole = std::fs::read(&file).unwrap();
        for damaged in [&whole[..whole.len() / 2], b"", b"\xff\xfe"] {
            std::fs::write(&file, damaged).unwrap();
            assert!(Db::read(&file).apps.is_empty());
            assert_eq!(std::fs::read(&file).unwrap(), damaged);
        }
    }

    #[test]
    fn a_write_that_fails_leaves_the_old_list() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("installed.json");
        db_with("org.example.One").write(&file).unwrap();
        // The new list cannot be written next to it: a directory has its name.
        std::fs::create_dir(dir.path().join("installed.json.tmp")).unwrap();
        assert!(db_with("org.example.Two").write(&file).is_err());
        assert!(Db::read(&file).apps.contains_key("org.example.One"));
    }

    fn zip_with(entries: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let f = std::fs::File::create(dir.path().join("a.zip")).unwrap();
        let mut w = zip::ZipWriter::new(f);
        for (name, data) in entries {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
        dir
    }

    /// A .tar.gz whose entry names are written raw, so `..` and absolute names get through.
    fn tar_with(entries: &[(&str, tar::EntryType, &str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let f = std::fs::File::create(dir.path().join("a.tar.gz")).unwrap();
        let gz = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for (name, kind, link, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_entry_type(*kind);
            if !link.is_empty() {
                h.as_gnu_mut().unwrap().linkname[..link.len()].copy_from_slice(link.as_bytes());
            }
            h.set_mode(0o644);
            h.set_size(data.len() as u64);
            h.set_cksum();
            b.append(&h, *data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
        dir
    }

    /// Extract `archive` into `<tmp>/out/x` and return (result, tmp root). Nothing may be
    /// written outside `x`.
    fn extract_into(tmp: &Path, archive: &str) -> Result<()> {
        extract(&tmp.join(archive), &tmp.join("out").join("x"))
    }

    fn outside_files(tmp: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for p in [
            tmp.join("evil.txt"),
            tmp.join("out").join("evil.txt"),
            tmp.join("abs.txt"),
        ] {
            if p.exists() {
                found.push(p);
            }
        }
        found
    }

    #[test]
    fn zip_normal_archive_extracts_and_strip_root_finds_the_folder() {
        let t = zip_with(&[("app-1.0/app.exe", b"x"), ("app-1.0/data/a.txt", b"y")]);
        extract_into(t.path(), "a.zip").unwrap();
        let x = t.path().join("out").join("x");
        assert!(x.join("app-1.0").join("app.exe").is_file());
        assert_eq!(single_subdir(&x).unwrap(), Some(x.join("app-1.0")));
    }

    #[test]
    fn single_subdir_is_none_with_several_entries() {
        let t = zip_with(&[("a.exe", b"x"), ("b.txt", b"y")]);
        extract_into(t.path(), "a.zip").unwrap();
        assert_eq!(
            single_subdir(&t.path().join("out").join("x")).unwrap(),
            None
        );
    }

    #[test]
    fn zip_parent_dir_entry_stays_inside() {
        let t = zip_with(&[("../evil.txt", b"x"), ("../../evil.txt", b"x")]);
        let _ = extract_into(t.path(), "a.zip");
        assert_eq!(outside_files(t.path()), Vec::<PathBuf>::new());
    }

    #[test]
    fn zip_absolute_entry_stays_inside() {
        let abs = t_abs();
        let t = zip_with(&[(abs.as_str(), b"x")]);
        let _ = extract_into(t.path(), "a.zip");
        assert!(!Path::new(&abs).exists());
    }

    /// An absolute path that cannot exist yet on the test machine.
    fn t_abs() -> String {
        let p = std::env::temp_dir().join(format!("simdam-abs-{}.txt", std::process::id()));
        p.display().to_string().replace('\\', "/")
    }

    #[test]
    fn tar_parent_dir_entry_stays_inside() {
        let t = tar_with(&[("../evil.txt", tar::EntryType::Regular, "", b"x")]);
        let _ = extract_into(t.path(), "a.tar.gz");
        assert_eq!(outside_files(t.path()), Vec::<PathBuf>::new());
    }

    #[test]
    fn tar_absolute_entry_stays_inside() {
        let abs = t_abs();
        let t = tar_with(&[(abs.as_str(), tar::EntryType::Regular, "", b"x")]);
        let _ = extract_into(t.path(), "a.tar.gz");
        assert!(!Path::new(&abs).exists());
    }

    #[test]
    fn tar_symlink_out_then_write_through_it_stays_inside() {
        let t = tar_with(&[
            ("link", tar::EntryType::Symlink, "..", b""),
            ("link/evil.txt", tar::EntryType::Regular, "", b"x"),
        ]);
        let _ = extract_into(t.path(), "a.tar.gz");
        assert_eq!(outside_files(t.path()), Vec::<PathBuf>::new());
    }

    #[test]
    fn tgz_extension_is_extracted_like_tar_gz() {
        let t = tar_with(&[("app.exe", tar::EntryType::Regular, "", b"x")]);
        std::fs::rename(t.path().join("a.tar.gz"), t.path().join("a.tgz")).unwrap();
        extract_into(t.path(), "a.tgz").unwrap();
        assert!(t.path().join("out").join("x").join("app.exe").is_file());
    }

    #[test]
    fn single_subdir_is_none_with_a_single_file() {
        let t = zip_with(&[("app.exe", b"x")]);
        extract_into(t.path(), "a.zip").unwrap();
        assert_eq!(
            single_subdir(&t.path().join("out").join("x")).unwrap(),
            None
        );
    }

    #[test]
    fn unknown_archive_type_is_refused() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a.rar"), b"x").unwrap();
        assert!(extract_into(t.path(), "a.rar").is_err());
    }

    #[test]
    fn safe_relative_accepts_paths_inside() {
        for ok in ["app.exe", "bin/app", "./bin/app", "a/b/c.exe"] {
            assert!(safe_relative(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn safe_relative_refuses_paths_outside() {
        for bad in [
            "",
            "..",
            "../app",
            "bin/../../app",
            "/usr/bin/sh",
            "C:/Windows/System32/cmd.exe",
            "C:app.exe",
            "bin\\..\\..\\app.exe",
            "\\\\server\\share\\app.exe",
            "app\nexe",
        ] {
            assert!(safe_relative(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn safe_file_name_accepts_plain_names() {
        for ok in ["app.AppImage", "photocraft-0.23.1-x86_64.tar.gz", "a b.zip"] {
            assert_eq!(safe_file_name(ok).unwrap(), ok);
        }
    }

    #[test]
    fn safe_file_name_refuses_paths() {
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "..\\x.exe",
            "C:x.exe",
            "x.exe:ads",
            "a\nb",
        ] {
            assert!(safe_file_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn expand_run_replaces_dir_and_keeps_arguments_whole() {
        let run = vec![
            "{dir}/bin/app".to_string(),
            "--data={dir}/data".to_string(),
            "a b; rm -rf /".to_string(),
        ];
        let dir = Path::new("/opt/apps/x");
        let argv = expand_run(&run, Some(dir));
        assert_eq!(
            argv,
            vec![
                format!("{}/bin/app", dir.display()),
                format!("--data={}/data", dir.display()),
                "a b; rm -rf /".to_string(),
            ]
        );
    }

    #[test]
    fn expand_run_without_dir_leaves_empty() {
        let argv = expand_run(&["{dir}app".to_string()], None);
        assert_eq!(argv, vec!["app".to_string()]);
    }

    #[test]
    fn prepare_exec_accepts_a_regular_file_inside() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("bin")).unwrap();
        std::fs::write(t.path().join("bin").join("app"), b"x").unwrap();
        prepare_exec(t.path(), Path::new("bin/app")).unwrap();
    }

    #[test]
    fn prepare_exec_refuses_a_missing_file() {
        let t = tempfile::tempdir().unwrap();
        assert!(prepare_exec(t.path(), Path::new("app")).is_err());
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn file_0644(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(p, b"x").unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn prepare_exec_makes_a_regular_file_executable() {
        let t = tempfile::tempdir().unwrap();
        file_0644(&t.path().join("app"));
        prepare_exec(t.path(), Path::new("app")).unwrap();
        assert_eq!(mode(&t.path().join("app")), 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_exec_accepts_a_symlink_to_a_file_inside() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("bin")).unwrap();
        file_0644(&t.path().join("bin").join("real"));
        std::os::unix::fs::symlink("bin/real", t.path().join("app")).unwrap();
        prepare_exec(t.path(), Path::new("app")).unwrap();
        assert_eq!(mode(&t.path().join("bin").join("real")), 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_exec_refuses_a_symlink_to_a_file_outside() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("app-root");
        std::fs::create_dir(&root).unwrap();
        let victim = t.path().join("victim");
        file_0644(&victim);
        std::os::unix::fs::symlink(&victim, root.join("app")).unwrap();
        assert!(prepare_exec(&root, Path::new("app")).is_err());
        assert_eq!(mode(&victim), 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_exec_refuses_a_path_through_a_directory_symlink_outside() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("app-root");
        let outside = t.path().join("outside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        file_0644(&outside.join("app"));
        std::os::unix::fs::symlink(&outside, root.join("bin")).unwrap();
        assert!(prepare_exec(&root, Path::new("bin/app")).is_err());
        assert_eq!(mode(&outside.join("app")), 0o644);
    }

    #[test]
    fn newer_compares_numbers_not_text() {
        for (new, old) in [
            ("v0.23.1", "v0.17.0"),
            ("v0.10.0", "v0.9.9"),
            ("artcraft-v0.41.1", "artcraft-v0.41.0"),
            ("1.143.17232", "1.143.9999"),
            ("v1.0.1", "v1.0"),
            ("1.0", "1.0-rc2"),
        ] {
            assert!(newer(new, old), "{new} > {old}");
            assert!(!newer(old, new), "{old} < {new}");
        }
    }

    #[test]
    fn newer_refuses_equal_or_unknown_versions() {
        for (new, old) in [
            ("v1.2.0", "1.2"),
            ("1.0-rc2", "1.0-rc1"),
            ("nightly", "v1.0"),
            ("v1.0", "nightly"),
            ("", ""),
            ("99999999999999999999999", "1"),
        ] {
            assert!(!newer(new, old), "{new:?} / {old:?}");
        }
    }

    fn app_with(kinds: Vec<InstallerKind>) -> App {
        let mut app: App = serde_json::from_value(serde_json::json!({
            "id": "org.example.App", "name": "App", "summary": "s", "license": "MIT",
            "homepage": "https://example.org", "source_code": "https://example.org",
            "topics": [], "installers": []
        }))
        .unwrap();
        app.installers = kinds
            .into_iter()
            .map(|kind| Installer {
                platform: crate::catalog::Platform::current().unwrap(),
                arch: Vec::new(),
                kind,
                run: Vec::new(),
            })
            .collect();
        app
    }

    fn dl(format: DownloadFormat, version: &str) -> InstallerKind {
        InstallerKind::Download(Download {
            format,
            version: Some(version.into()),
            ..pinned("https://example.org/a.zip", Some(SHA))
        })
    }

    fn installed(kind: InstallerKind, version: Option<&str>) -> Installed {
        Installed {
            method: String::new(),
            installer: app_with(vec![kind]).installers.remove(0),
            version: version.map(str::to_string),
            run: Vec::new(),
            dir: None,
            files: Vec::new(),
            offered: None,
        }
    }

    #[test]
    fn offer_reads_the_lines_of_winget() {
        let lines = words_of(
            "Nom                          ID                Version   Disponible\r\n\
             ----------------------------------------------------------------\r\n\
             7-Zip 26.05 (x64)            7zip.7zip         26.05     26.06\r\n\
             Mozilla Firefox (x64 en-US)  Mozilla.Firefox   159.0     162.0.2\r\n\
             Acme                         Acme.Acme         < 2.0     2.1\r\n\
             Old                          Old.Old           3.0       2.9\r\n\
             Odd                          Odd.Odd           Unknown   1.0\r\n\
             Short                        Short.Short       1.0\r\n",
        );
        let got = |p| offer(&lines, p);
        assert_eq!(got("7zip.7zip").as_deref(), Some("26.06"));
        assert_eq!(got("Mozilla.Firefox").as_deref(), Some("162.0.2"));
        assert_eq!(got("Acme.Acme").as_deref(), Some("2.1"));
        // Never a downgrade, never a guess.
        for p in ["Old.Old", "Odd.Odd", "Short.Short", "Mozilla", "7zip.7zi"] {
            assert_eq!(got(p), None, "{p}");
        }
    }

    #[test]
    fn a_winget_app_is_updated_when_winget_offers_more() {
        let winget = InstallerKind::Winget {
            package: "7zip.7zip".into(),
        };
        let mut rec = installed(winget, Some("26.05"));
        let app: App = serde_json::from_value(serde_json::json!({
            "id": "a.b.c", "name": "7-Zip", "summary": "s", "license": "MIT",
            "homepage": "https://example.org", "source_code": "https://example.org",
            "topics": [], "installers": [
                {"platform": crate::catalog::Platform::current(), "kind": "winget", "package": "7zip.7zip"}
            ]
        }))
        .unwrap();
        assert!(update_for(&app, &rec).is_none());
        rec.offered = Some("26.06".into());
        if paths::which("winget").is_some() {
            assert_eq!(new_version(update_for(&app, &rec).unwrap(), &rec), "26.06");
        }
        // The answer of winget is never kept on disk.
        assert!(!serde_json::to_string(&rec).unwrap().contains("26.06"));
    }

    #[test]
    fn update_for_takes_the_installed_format() {
        use DownloadFormat::{Archive, Installer as Setup};
        let app = app_with(vec![dl(Setup, "2.0"), dl(Archive, "2.0")]);
        let rec = installed(dl(Archive, "1.0"), Some("1.0"));
        let found = update_for(&app, &rec).unwrap();
        assert!(matches!(&found.kind, InstallerKind::Download(d) if d.format == Archive));
        assert_eq!(new_version(found, &rec), "2.0");
    }

    #[test]
    fn update_for_finds_nothing_to_do() {
        use DownloadFormat::{Archive, Binary};
        let app = app_with(vec![dl(Archive, "2.0")]);
        for rec in [
            installed(dl(Archive, "2.0"), Some("2.0")),
            // Installed from "latest", past the catalog: never a downgrade.
            installed(dl(Archive, "2.1"), Some("2.1")),
            installed(dl(Archive, "1.0"), None),
            installed(dl(Binary, "1.0"), Some("1.0")),
            installed(
                InstallerKind::Winget {
                    package: "a".into(),
                },
                Some("1.0"),
            ),
        ] {
            assert!(update_for(&app, &rec).is_none(), "{rec:?}");
        }
    }

    fn put(dir: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    #[test]
    fn swap_in_keeps_what_the_app_added_and_drops_old_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (new, app) = (tmp.path().join("new"), tmp.path().join("app"));
        put(&app, &[("app.exe", "1"), ("old.dll", "1")]);
        let shipped = list_files(&app).unwrap();
        put(&app, &[("data/settings.json", "mine")]);
        put(&new, &[("app.exe", "2")]);
        swap_in(&new, &app, &shipped, &no_report).unwrap();
        assert_eq!(list_files(&app).unwrap(), ["app.exe", "data/settings.json"]);
        assert_eq!(std::fs::read_to_string(app.join("app.exe")).unwrap(), "2");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn swap_in_keeps_the_old_directory_when_its_files_are_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let (new, app) = (tmp.path().join("new"), tmp.path().join("app"));
        put(&app, &[("app.exe", "1"), ("settings.json", "mine")]);
        put(&new, &[("app.exe", "2")]);
        swap_in(&new, &app, &[], &no_report).unwrap();
        assert_eq!(list_files(&app).unwrap(), ["app.exe"]);
        assert!(sibling_dir(&app, "old").join("settings.json").is_file());
    }

    #[test]
    fn swap_in_puts_the_old_version_back_when_the_new_one_cannot_move() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        put(&app, &[("app.exe", "1")]);
        assert!(swap_in(&tmp.path().join("missing"), &app, &[], &no_report).is_err());
        assert_eq!(std::fs::read_to_string(app.join("app.exe")).unwrap(), "1");
    }

    #[test]
    fn staging_dir_is_next_to_the_app_dir() {
        let apps = Path::new("data").join("apps");
        let s = staging_dir(&apps.join("org.qgis.qgis"));
        assert_eq!(s.parent(), Some(apps.as_path()));
        assert_ne!(s, apps.join("org.qgis.qgis"));
    }

    /// The first question comes at once, the others after a pause.
    #[test]
    fn gone_leaves_time_between_two_questions() {
        let pause = Duration::from_millis(200);
        let start = std::time::Instant::now();
        let mut asked = Vec::new();
        gone(
            || {
                asked.push(start.elapsed());
                Some(true)
            },
            3,
            pause,
        );
        assert!(asked[0] < pause, "{asked:?}");
        assert!(asked[1] >= pause && asked[2] >= pause * 2, "{asked:?}");
    }

    #[test]
    fn only_one_code_of_winget_means_not_installed() {
        assert_eq!(winget_found(0), Some(true));
        assert_eq!(winget_found(0x8A15_0014_u32 as i32), Some(false));
        for code in [1, -1, 0x8A15_0001_u32 as i32] {
            assert_eq!(winget_found(code), None, "{code}");
        }
    }

    /// Runs itself again with a fake winget as the only program on PATH.
    #[cfg(target_os = "linux")]
    #[test]
    fn winget_is_asked_about_the_package() {
        const WANT: &str = "RUBIGO_TEST_WANT";
        if let Ok(want) = std::env::var(WANT) {
            assert_eq!(format!("{:?}", winget_has("Example.App")), want);
            // It says that the removal went well, then never says that the app is gone.
            let e = uninstall_winget("Example.App", Duration::ZERO, &no_report).unwrap_err();
            assert!(e.to_string().contains("still installed"), "{e}");
            return;
        }
        for (code, want) in [(0, "Some(true)"), (1, "None")] {
            let dir = tempfile::tempdir().unwrap();
            let body = format!(
                "#!/bin/sh\n[ \"$3\" = Example.App ] || exit 9\n\
                 [ \"$1\" = uninstall ] && exit 0\nexit {code}\n"
            );
            // Written by another process: a file still open for writing here cannot be started.
            let write = "printf %s \"$1\" > \"$2\" && chmod +x \"$2\"";
            let written = Command::new("/bin/sh")
                .args(["-c", write, "sh", &body])
                .arg(dir.path().join("winget"))
                .status();
            assert!(written.unwrap().success());
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "install::tests::winget_is_asked_about_the_package",
                ])
                .env("PATH", dir.path())
                .env(WANT, want)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
        }
    }

    #[test]
    fn only_a_setup_program_without_a_directory_has_its_own_setup() {
        let own = |format, dir: Option<&str>| {
            let mut dl = pinned("https://example.org/x", Some(SHA));
            dl.format = format;
            has_own_setup(&Installed {
                method: String::new(),
                installer: Installer {
                    platform: crate::catalog::Platform::Windows,
                    arch: Vec::new(),
                    kind: InstallerKind::Download(dl),
                    run: Vec::new(),
                },
                version: None,
                run: Vec::new(),
                dir: dir.map(PathBuf::from),
                files: Vec::new(),
                offered: None,
            })
        };
        assert!(own(DownloadFormat::Installer, None));
        assert!(!own(DownloadFormat::Installer, Some("App.app")));
        assert!(!own(DownloadFormat::Archive, None));
    }

    #[test]
    fn staging_dir_differs_for_two_apps_of_one_publisher() {
        let apps = Path::new("data").join("apps");
        assert_ne!(
            staging_dir(&apps.join("org.qgis.qgis")),
            staging_dir(&apps.join("org.qgis.other"))
        );
    }

    #[test]
    fn staging_dir_can_never_be_the_dir_of_an_app() {
        let apps = Path::new("data").join("apps");
        for id in ["org.qgis.qgis", "org.qgis", "org.qgis.qgis.staging"] {
            let s = staging_dir(&apps.join(id));
            let name = s.file_name().unwrap().to_str().unwrap();
            assert!(!paths::is_valid_app_id(name), "{name} is also an app id");
        }
    }
}
