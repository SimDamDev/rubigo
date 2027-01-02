//! egui front end.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Layout, Rect, RichText, Sense,
    Stroke, StrokeKind, TextFormat, TextStyle, UiBuilder, Vec2, pos2, vec2,
};

use crate::catalog::{
    App, Catalog, Flaw, InstallerKind, LauncherFile, LauncherRelease, Maturity, Platform, Problem,
    SignatureStatus,
};
use crate::close;
use crate::found;
use crate::install::{self, Db, Event};
use crate::lock;
use crate::notify::{self, Kind};
use crate::queue::{End, Job, Jobs, Op, Queue, Round};
use crate::selfupdate;
use crate::setup;

const ACCENT: Color32 = Color32::from_rgb(124, 92, 255);

/// The accent colour for the dark and the light theme: the one chosen in the settings of
/// Windows, else the purple of Rubigo.
fn system_accent() -> [Color32; 2] {
    #[cfg(windows)]
    if let Ok(palette) = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent")
        .and_then(|key| key.get_value("AccentPalette"))
        // Eight colours of four bytes, from the lightest to the darkest. Windows itself takes
        // the second on a dark ground and the fifth on a light one.
        && palette.len() >= 20
    {
        return [4, 16].map(|i| Color32::from_rgb(palette[i], palette[i + 1], palette[i + 2]));
    }
    [ACCENT; 2]
}

fn accent(v: &egui::Visuals) -> Color32 {
    v.selection.bg_fill
}

/// Black or white, whichever reads best on this colour.
fn text_on(color: Color32) -> Color32 {
    if color.intensity() > 0.45 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}
const GREEN: Color32 = Color32::from_rgb(46, 170, 104);
const RED: Color32 = Color32::from_rgb(220, 72, 72);
const AMBER: Color32 = Color32::from_rgb(222, 150, 40);
const CARD_MIN_WIDTH: f32 = 290.0;
const CARD_HEIGHT: f32 = 156.0;
const GAP: f32 = 14.0;

/// `color` as text: darker on the light theme, where the plain colour is too pale to read.
fn ink(ui: &egui::Ui, color: Color32) -> Color32 {
    if ui.visuals().dark_mode {
        color
    } else {
        Color32::from_rgb(
            (f32::from(color.r()) * 0.62) as u8,
            (f32::from(color.g()) * 0.62) as u8,
            (f32::from(color.b()) * 0.62) as u8,
        )
    }
}

/// True where the window follows the habits of macOS: rounder corners, darker ground, the open
/// page filled and not underlined. A debug build shows it anywhere with RUBIGO_LOOK=macos.
fn mac() -> bool {
    cfg!(target_os = "macos")
        || cfg!(debug_assertions) && std::env::var("RUBIGO_LOOK").is_ok_and(|look| look == "macos")
}

/// Corners of buttons.
fn round() -> u8 {
    if mac() { 8 } else { 4 }
}

/// Corners of cards.
fn round_card() -> u8 {
    if mac() { 12 } else { 8 }
}

struct Toast {
    text: String,
    ok: bool,
    shown: Instant,
    /// How long it stays in sight.
    stay: Duration,
}

impl Toast {
    fn new(text: String, ok: bool) -> Self {
        Self {
            text,
            ok,
            shown: Instant::now(),
            stay: Duration::from_secs(4),
        }
    }
}

/// Rubigo reads the catalog again by itself after this time, to learn of new versions.
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);

enum Loaded {
    Loading,
    Ready {
        catalog: Catalog,
        warning: Option<String>,
    },
    Failed(String),
}

/// The user asked to close the window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Closing {
    No,
    /// Something is being installed: the window asks what to do.
    Ask,
    /// Close once the app in progress is done. Nothing else starts.
    AfterThis,
    /// Nothing stands in the way any more.
    Now,
}

#[derive(Clone, PartialEq)]
enum View {
    Discover,
    Installed,
    Updates,
    Topic(String),
}

pub struct LauncherApp {
    source: String,
    loaded: Arc<Mutex<Loaded>>,
    /// The apps Rubigo installed: what `installed.json` holds.
    db: Arc<Mutex<Db>>,
    /// `db` and the apps found on this computer: what the window shows.
    all: Arc<Mutex<Db>>,
    /// Last time the catalog was read, and whether it is being read now.
    checked: Arc<Mutex<(Instant, bool)>>,
    /// The version of Rubigo the user was already told about.
    announced: Arc<Mutex<Option<String>>>,
    focused: bool,
    jobs: Jobs,
    toasts: Arc<Mutex<Vec<Toast>>>,
    view: View,
    query: String,
    selected: Option<String>,
    /// The page of the selected app was opened just now: bring it into view.
    opened: bool,
    /// What is still to do, whatever button asked for it. One at a time: Windows refuses two
    /// setups at once.
    queue: Queue,
    closing: Closing,
    /// A second Rubigo was started: show this window, and the Updates page if it says so.
    asked: Arc<Mutex<Option<bool>>>,
    /// The maturities the user chose to hide.
    hidden: HashSet<String>,
    /// The update of Rubigo itself, once started.
    self_job: Arc<Mutex<Option<Job>>>,
    /// Does Windows run `rubigo notify` for this user? None until it answers.
    #[cfg(windows)]
    notices: Arc<Mutex<Option<bool>>>,
    /// The colour last given to the title bar of Windows.
    #[cfg(windows)]
    title_bar: Option<Color32>,
}

impl LauncherApp {
    pub fn new(cc: &eframe::CreationContext<'_>, source: String, updates: bool) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let jobs = Jobs::default();
        let app = Self {
            source,
            loaded: Arc::new(Mutex::new(Loaded::Loading)),
            db: Arc::new(Mutex::new(Db::load())),
            all: Arc::new(Mutex::new(Db::load())),
            checked: Arc::new(Mutex::new((Instant::now(), false))),
            announced: Arc::default(),
            focused: true,
            jobs: jobs.clone(),
            toasts: Arc::default(),
            view: if updates {
                View::Updates
            } else {
                View::Discover
            },
            query: String::new(),
            selected: None,
            opened: false,
            queue: Queue::new(jobs),
            closing: Closing::No,
            asked: Arc::default(),
            hidden: HashSet::new(),
            self_job: Arc::default(),
            #[cfg(windows)]
            notices: Arc::default(),
            #[cfg(windows)]
            title_bar: None,
        };
        app.reload(&cc.egui_ctx);
        #[cfg(windows)]
        {
            let notices = app.notices.clone();
            std::thread::spawn(move || {
                let on = notify::enabled();
                *notices.lock().unwrap() = Some(on);
            });
        }
        app
    }

    /// Show this window when another Rubigo asks for it: there is never a second one.
    pub fn listen(&self, ctx: &egui::Context) {
        let (asked, ctx) = (self.asked.clone(), ctx.clone());
        std::thread::spawn(move || {
            loop {
                if let Some(updates) = lock::window_asked() {
                    *asked.lock().unwrap() = Some(updates);
                    ctx.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
    }

    /// Rubigo downloads its own update: it closes at the end, so nothing new starts.
    fn updates_itself(&self) -> bool {
        (self.self_job.lock().unwrap().as_ref()).is_some_and(|j| j.running)
    }

    /// Closing during an installation would lose the rest of the queue and the result of the app
    /// in progress: ask first.
    fn close_or_ask(&mut self, ctx: &egui::Context) {
        let (running, busy) = {
            let jobs = self.jobs.lock().unwrap();
            (
                jobs.values().any(|j| j.running),
                jobs.values().any(Job::busy),
            )
        };
        if self.closing == Closing::AfterThis && !running {
            self.closing = Closing::Now;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.closing == Closing::Ask && !busy {
            self.closing = Closing::No;
        }
        let free = self.closing == Closing::Now || !busy || self.updates_itself();
        if !free && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // The close button of the taskbar also works on a minimized window.
            show_window(ctx);
            if self.closing == Closing::No {
                self.closing = Closing::Ask;
            }
        }
    }

    /// The question of `close_or_ask`, over the whole window.
    fn closing_question(&mut self, ctx: &egui::Context) {
        if !matches!(self.closing, Closing::Ask | Closing::AfterThis) {
            return;
        }
        let name = match &*self.loaded.lock().unwrap() {
            Loaded::Ready { catalog, .. } => running_app(catalog, &self.jobs),
            _ => None,
        };
        let setup = (self.jobs.lock().unwrap().values()).find_map(|j| j.setup.clone());
        let name = name.as_deref().unwrap_or("an app");
        let waiting = self.queue.len();
        let shown = egui::Modal::new(egui::Id::unique("closing")).show(ctx, |ui| {
            ui.set_width(380.0);
            let after = self.closing == Closing::AfterThis;
            ui.label(
                RichText::new(match after {
                    true => "Rubigo is about to close",
                    false => "Rubigo is still working",
                })
                .font(semibold(18.0))
                .strong(),
            );
            ui.add_space(4.0);
            ui.label(match after {
                true => format!("It closes as soon as {name} is done."),
                false => {
                    format!("It is working on {name}. What is cut short may have to be redone.")
                }
            });
            let queue = match waiting {
                0 => None,
                1 => Some("1 app still waits. It is not touched if Rubigo closes.".to_owned()),
                n => Some(format!(
                    "{n} apps still wait. They are not touched if Rubigo closes."
                )),
            };
            if let Some(line) = queue {
                ui.label(line);
            }
            if let Some(stop) = &setup {
                ui.add_space(6.0);
                waiting_line(ui, name, stop);
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let stay = accent_button(ui, "Keep Rubigo open").clicked();
                let leave = !after && outline_button(ui, "Close after this one").clicked();
                (stay, leave)
            })
            .inner
        });
        let (stay, leave) = shown.inner;
        if leave {
            self.closing = Closing::AfterThis;
            ctx.request_repaint();
        } else if stay || shown.should_close() {
            self.closing = Closing::No;
            ctx.request_repaint();
        }
    }

    /// Read the catalog from scratch, behind a spinner.
    fn reload(&self, ctx: &egui::Context) {
        *self.loaded.lock().unwrap() = Loaded::Loading;
        self.check(ctx, false);
    }

    /// Read the catalog again in the background and tell what is new. The window keeps showing
    /// the catalog it has. `asked`: the user clicked, so say something in every case.
    fn check(&self, ctx: &egui::Context, asked: bool) {
        {
            let mut checked = self.checked.lock().unwrap();
            if checked.1 {
                return;
            }
            *checked = (Instant::now(), true);
        }
        install::refresh_tools();
        let (loaded, source, toasts, ctx) = (
            self.loaded.clone(),
            self.source.clone(),
            self.toasts.clone(),
            ctx.clone(),
        );
        let (db, all, checked, announced) = (
            self.db.clone(),
            self.all.clone(),
            self.checked.clone(),
            self.announced.clone(),
        );
        std::thread::spawn(move || {
            let mut toast = None;
            match crate::catalog::load(&source) {
                Ok((catalog, warning)) => {
                    let look = || found::merge(&db.lock().unwrap().clone(), &catalog.apps);
                    // winget takes seconds to answer: show the catalog before asking.
                    *all.lock().unwrap() = look();
                    *loaded.lock().unwrap() = Loaded::Ready {
                        catalog: catalog.clone(),
                        warning: warning.clone(),
                    };
                    ctx.request_repaint();
                    install::refresh_offers();
                    let merged = look();
                    let updates = catalog
                        .apps
                        .iter()
                        .filter(|a| has_update(a, &merged))
                        .count();
                    let new = selfupdate::available(&catalog).map(|r| r.version.clone());
                    let mut told = announced.lock().unwrap();
                    if let Some(version) = new.filter(|v| asked || told.as_ref() != Some(v)) {
                        let mut t = Toast::new(format!("Rubigo {version} is available"), true);
                        t.stay = Duration::from_secs(15);
                        toast = Some(t);
                        *told = Some(version);
                    } else if asked && warning.is_some() {
                        toast = Some(Toast::new("Could not check: no connection".into(), false));
                    } else if asked {
                        let version = env!("CARGO_PKG_VERSION");
                        let text = match updates {
                            0 => format!("Rubigo {version} and your apps are up to date"),
                            1 => "1 app can be updated".to_owned(),
                            n => format!("{n} apps can be updated"),
                        };
                        toast = Some(Toast::new(text, true));
                    }
                    *all.lock().unwrap() = merged;
                }
                Err(e) => {
                    let mut loaded = loaded.lock().unwrap();
                    if !matches!(*loaded, Loaded::Ready { .. }) {
                        *loaded = Loaded::Failed(format!("{e:#}"));
                    } else if asked {
                        toast = Some(Toast::new(format!("Could not check: {e:#}"), false));
                    }
                }
            }
            toasts.lock().unwrap().extend(toast);
            checked.lock().unwrap().1 = false;
            ctx.request_repaint();
        });
    }

    /// Look again at what is installed on this computer, in the background.
    fn rescan(&self, ctx: &egui::Context) {
        let (loaded, db, all, ctx) = (
            self.loaded.clone(),
            self.db.clone(),
            self.all.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            rescan(&loaded, &db, &all);
            ctx.request_repaint();
        });
    }

    fn desk(&self) -> Desk {
        Desk {
            loaded: self.loaded.clone(),
            db: self.db.clone(),
            all: self.all.clone(),
            jobs: self.jobs.clone(),
            toasts: self.toasts.clone(),
            round: self.queue.round.clone(),
        }
    }

    fn start(&self, ctx: &egui::Context, app: &App, op: Op) {
        let (desk, ctx, app) = (self.desk(), ctx.clone(), app.clone());
        (desk.jobs.lock().unwrap()).insert(app.id.clone(), Job::running(op));
        std::thread::spawn(move || {
            let repaint = || ctx.request_repaint();
            run_job(&desk, &app, op, &repaint, |report| {
                work(&desk, &app, op, report)
            });
        });
    }

    /// Download the setup program of a later Rubigo, start it and close.
    fn update_self(&self, ctx: &egui::Context, version: String, file: LauncherFile) {
        let (job, ctx) = (self.self_job.clone(), ctx.clone());
        *job.lock().unwrap() = Some(Job::running(Op::Update));
        std::thread::spawn(move || {
            let report = |ev: Event| {
                if let (Event::Progress(p), Some(job)) = (ev, job.lock().unwrap().as_mut()) {
                    job.progress = p;
                }
                ctx.request_repaint();
            };
            let result = caught(|| {
                let cache = crate::paths::cache_dir();
                let setup = selfupdate::fetch(cache, &file, &version, &report)?;
                selfupdate::run_setup(&setup)
            });
            match result {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => {
                    if let Some(job) = job.lock().unwrap().as_mut() {
                        job.running = false;
                        job.error = Some(format!("{e:#}"));
                    }
                }
            }
            ctx.request_repaint();
        });
    }

    /// Switch the notifications on or off, and show one so that the user knows how they look.
    #[cfg(windows)]
    fn set_notices(&self, ctx: &egui::Context, on: bool) {
        let (notices, toasts, ctx) = (self.notices.clone(), self.toasts.clone(), ctx.clone());
        *notices.lock().unwrap() = None;
        std::thread::spawn(move || {
            let result = notify::set_enabled(on).and_then(|()| {
                if on {
                    notify::show(
                        "Rubigo will tell you here",
                        "Update, wait, or a security flaw is fixed: you will know what to do.",
                    )?;
                }
                Ok(())
            });
            let now = notify::enabled();
            *notices.lock().unwrap() = Some(now);
            if let Err(e) = result {
                let text = format!("Could not change the notifications: {e:#}");
                toasts.lock().unwrap().push(Toast::new(text, false));
            }
            ctx.request_repaint();
        });
    }

    fn toast(&self, text: String, ok: bool) {
        self.toasts.lock().unwrap().push(Toast::new(text, ok));
    }
}

/// What a job reads and writes. The window holds the same.
#[derive(Clone)]
struct Desk {
    loaded: Arc<Mutex<Loaded>>,
    db: Arc<Mutex<Db>>,
    all: Arc<Mutex<Db>>,
    jobs: Jobs,
    toasts: Arc<Mutex<Vec<Toast>>>,
    round: Arc<Mutex<Round>>,
}

/// A crash of `work` is a failure like another: what waits for its end must not wait forever.
fn caught<T>(work: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|crash| {
        let why = (crash.downcast_ref::<&str>().copied())
            .or_else(|| crash.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("no reason given");
        Err(anyhow::anyhow!("Rubigo itself made an error: {why}"))
    })
}

/// Do `work` for this app, then tell the window and the queue how it ended.
fn run_job(
    desk: &Desk,
    app: &App,
    op: Op,
    repaint: &(dyn Fn() + Sync),
    work: impl FnOnce(install::Report) -> anyhow::Result<()>,
) {
    let report = |ev: Event| {
        if let Some(job) = desk.jobs.lock().unwrap().get_mut(&app.id) {
            match ev {
                Event::Log(line) => job.log.push(line),
                Event::Progress(p) => job.progress = p,
                Event::Waiting(stop) => job.setup = Some(stop),
            }
        }
        repaint();
    };
    let result = caught(|| work(&report));
    let _ = caught(|| {
        rescan(&desk.loaded, &desk.db, &desk.all);
        Ok(())
    });
    let end = match &result {
        Ok(()) => End::Done,
        Err(e) if e.is::<setup::Unsure>() => End::Unsure,
        Err(_) => End::Failed,
    };
    let (text, ok) = match (&result, op) {
        _ if end == End::Unsure => (format!("{}: to check", app.name), false),
        (Ok(()), Op::Install) => (format!("{} is installed", app.name), true),
        (Ok(()), Op::Update | Op::CloseAndUpdate) => (format!("{} is up to date", app.name), true),
        (Ok(()), Op::Remove) => (format!("{} was removed", app.name), true),
        (Err(_), Op::Install) => (format!("Could not install {}", app.name), false),
        (Err(_), Op::Update | Op::CloseAndUpdate) => {
            (format!("Could not update {}", app.name), false)
        }
        (Err(_), Op::Remove) => (format!("Could not remove {}", app.name), false),
    };
    desk.toasts.lock().unwrap().push(Toast::new(text, ok));
    if matches!(op, Op::Update | Op::CloseAndUpdate) || end == End::Unsure {
        desk.round.lock().unwrap().note(&app.name, end);
    }
    if let Some(job) = desk.jobs.lock().unwrap().get_mut(&app.id) {
        job.running = false;
        job.progress = None;
        job.setup = None;
        job.unsure = end == End::Unsure;
        if let Err(e) = result {
            job.log.push(format!("Error: {e:#}"));
            job.in_use = e.downcast_ref::<close::InUse>().is_some();
            job.error = Some(if job.in_use {
                format!("{} is open", app.name)
            } else {
                format!("{e:#}")
            });
        }
    }
    repaint();
}

/// Install, update or remove the app, and write it in the list.
fn work(desk: &Desk, app: &App, op: Op, report: install::Report) -> anyhow::Result<()> {
    // Ten minutes at most, as for another setup of Windows.
    let _lock = lock::installing(300, Duration::from_secs(2), report)?;
    // Another Rubigo may have done it meanwhile.
    desk.db.lock().unwrap().refresh();
    rescan(&desk.loaded, &desk.db, &desk.all);
    if done(app, op, &desk.all.lock().unwrap()) {
        return Ok(());
    }
    match op {
        Op::Install => {
            let rec = try_install(app, report)?;
            desk.db.lock().unwrap().change(|apps| {
                apps.insert(app.id.clone(), rec);
            })
        }
        Op::Update | Op::CloseAndUpdate => {
            let rec = desk.all.lock().unwrap().apps.get(&app.id).cloned();
            let closed = match rec.as_ref().and_then(|r| r.dir.as_deref()) {
                Some(dir) if op == Op::CloseAndUpdate => close::close_app(dir),
                _ => Ok(()),
            };
            let reopen = op == Op::CloseAndUpdate && closed.is_ok();
            let done = closed.and_then(|()| try_update(app, rec.clone(), report));
            // It was open before: open it again, in its new version or in the old one.
            if reopen
                && let Some(rec) = done.as_ref().ok().or(rec.as_ref())
                && let Err(e) = install::launch(rec)
            {
                report(Event::Log(format!("Could not open it again: {e:#}")));
            }
            let rec = done?;
            desk.db.lock().unwrap().change(|apps| {
                apps.insert(app.id.clone(), rec);
            })
        }
        Op::Remove => {
            let rec = desk.all.lock().unwrap().apps.get(&app.id).cloned();
            if let Some(rec) = rec {
                try_remove(app, &rec, report)?;
            }
            desk.db.lock().unwrap().change(|apps| {
                apps.remove(&app.id);
            })
        }
    }
}

/// Bring the window back to the front, also from the taskbar.
fn show_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

/// Try the usable installers in preference order until one succeeds.
fn try_install(app: &App, report: install::Report) -> anyhow::Result<install::Installed> {
    install::first_that_works(&install::candidates(app), report, |inst| {
        install::install(app, inst, None, report)
    })
}

/// Install the newer version pinned in the catalog, with the installer that was used before.
fn try_update(
    app: &App,
    rec: Option<install::Installed>,
    report: install::Report,
) -> anyhow::Result<install::Installed> {
    let rec = rec.ok_or_else(|| anyhow::anyhow!("{} is not installed", app.name))?;
    let inst = install::update_for(app, &rec)
        .ok_or_else(|| anyhow::anyhow!("{} is already up to date", app.name))?;
    install::install(app, inst, Some(&rec), report)
}

/// Remove the app. Windows itself removes a copy that came with its own setup program: open the
/// page where the user does it, and say so rather than announce a removal that did not happen.
fn try_remove(app: &App, rec: &install::Installed, report: install::Report) -> anyhow::Result<()> {
    if cfg!(windows) && install::has_own_setup(rec) && found::listed(&app.name, &app.developer) {
        open::that("ms-settings:appsfeatures")?;
        anyhow::bail!(
            "Windows removes this app: choose {} in the Settings window that just opened",
            app.name
        );
    }
    install::uninstall(&app.id, rec, report)
}

/// Merge what Rubigo installed with what is on this computer. Holds one lock at a time.
fn rescan(loaded: &Mutex<Loaded>, db: &Mutex<Db>, all: &Mutex<Db>) {
    let apps = match &*loaded.lock().unwrap() {
        Loaded::Ready { catalog, .. } => catalog.apps.clone(),
        _ => return,
    };
    let own = db.lock().unwrap().clone();
    let merged = found::merge(&own, &apps);
    *all.lock().unwrap() = merged;
}

/// Is this app installed, with a newer version in the catalog?
fn has_update(app: &App, db: &Db) -> bool {
    db.apps
        .get(&app.id)
        .is_some_and(|rec| install::update_for(app, rec).is_some())
}

/// What the queue starts now. An app that was updated since by other means leaves the queue.
fn next_job(queue: &mut Queue, apps: &[App], db: &Db, held: bool) -> Option<(App, Op)> {
    queue.retain(|id, op| {
        (apps.iter()).any(|a| a.id == id && (op != Op::Update || has_update(a, db)))
    });
    let (id, op) = queue.pop(held)?;
    let app = apps.iter().find(|a| a.id == id)?;
    Some((app.clone(), op))
}

/// Is there nothing left to do for `op`?
fn done(app: &App, op: Op, db: &Db) -> bool {
    match op {
        Op::Install => db.apps.contains_key(&app.id),
        Op::Update | Op::CloseAndUpdate => !has_update(app, db),
        Op::Remove => !db.apps.contains_key(&app.id),
    }
}

/// The name of the app that is being installed, updated or removed.
fn running_app(catalog: &Catalog, jobs: &Mutex<HashMap<String, Job>>) -> Option<String> {
    let jobs = jobs.lock().unwrap();
    let (id, _) = jobs.iter().find(|(_, j)| j.running)?;
    let app = catalog.apps.iter().find(|a| &a.id == id)?;
    Some(app.name.clone())
}

/// A failure is forgotten once there is nothing left to do for its app.
fn forget_done(jobs: &mut HashMap<String, Job>, apps: &[&App], db: &Db) {
    jobs.retain(|id, job| {
        let app = apps.iter().find(|a| &a.id == id);
        !job.failed() || !app.is_some_and(|a| done(a, job.op, db))
    });
}

/// The family for titles and names. egui's `strong()` only changes the colour.
fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// The font of the system, on Windows and macOS. Elsewhere, and for the signs it lacks, egui's own.
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let base = fonts.families[&FontFamily::Proportional].clone();
    let (regular, bold) = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let dir = std::path::Path::new(&root).join("Fonts");
        (dir.join("segoeui.ttf"), dir.join("seguisb.ttf"))
    } else if cfg!(target_os = "macos") {
        // One file for every weight, and egui draws the default one: titles stand out by size.
        let file = std::path::PathBuf::from("/System/Library/Fonts/SFNS.ttf");
        (file.clone(), file)
    } else {
        Default::default()
    };
    for (family, name, file) in [
        (FontFamily::Proportional, "system", regular),
        (FontFamily::Name("semibold".into()), "system-semibold", bold),
    ] {
        let mut names = base.clone();
        if let Ok(bytes) = std::fs::read(file) {
            let data = Arc::new(egui::FontData::from_owned(bytes));
            fonts.font_data.insert(name.to_owned(), data);
            names.insert(0, name.to_owned());
        }
        if let Some(icons) = icon_font() {
            let data = Arc::new(egui::FontData::from_static(icons));
            fonts.font_data.insert("icons".to_owned(), data);
            names.push("icons".to_owned());
        }
        fonts.families.insert(family, names);
    }
    ctx.set_fonts(fonts);
}

/// The icon font of Windows 11, else the one of Windows 10. They share their numbers.
#[cfg(windows)]
fn icon_font() -> Option<&'static [u8]> {
    static FONT: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let root = std::env::var_os("SystemRoot")?;
        let dir = std::path::Path::new(&root).join("Fonts");
        ["SegoeIcons.ttf", "segmdl2.ttf"]
            .iter()
            .find_map(|file| std::fs::read(dir.join(file)).ok())
    })
    .as_deref()
}

#[cfg(not(windows))]
fn icon_font() -> Option<&'static [u8]> {
    None
}

/// A sign and a text: the icon of Windows where its font is there, else a sign egui can draw.
fn icon_text(icon: &str, other: &str, text: &str) -> String {
    let sign = if icon_font().is_some() { icon } else { other };
    format!("{sign}  {text}")
}

/// Gives the title bar of Windows the colour of the window, so that they read as one.
#[cfg(windows)]
fn blend_title_bar(frame: &eframe::Frame, color: Color32) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DwmSetWindowAttribute};
    let Ok(handle) = frame.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(window) = handle.as_raw() {
        let value = u32::from_le_bytes([color.r(), color.g(), color.b(), 0]);
        // SAFETY: the window is alive (we hold its frame) and the size is the one of the value.
        // Windows 10 does not know this attribute and answers with an error, without harm.
        unsafe {
            DwmSetWindowAttribute(
                window.hwnd.get() as _,
                DWMWA_CAPTION_COLOR as u32,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            );
        }
    }
}

fn setup_style(ctx: &egui::Context) {
    let accents = system_accent();
    ctx.all_styles_mut(|s| {
        s.text_styles
            .insert(TextStyle::Heading, FontId::proportional(24.0));
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.0));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(14.0));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(11.5));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.0));
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(12.0, 5.0);
        s.spacing.interact_size.y = 26.0;

        let v = &mut s.visuals;
        let radius = CornerRadius::same(round());
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = radius;
        }
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        let accent = accents[usize::from(!v.dark_mode)];
        v.selection.bg_fill = accent;
        v.selection.stroke = Stroke::new(1.0, text_on(accent));
        // The usual grey of egui is under 4.5:1 on these grounds.
        v.widgets.noninteractive.fg_stroke.color =
            Color32::from_gray(if v.dark_mode { 215 } else { 45 });
        v.weak_text_color = Some(Color32::from_gray(if v.dark_mode { 165 } else { 100 }));
        v.hyperlink_color = accent;
        if v.dark_mode && mac() {
            v.panel_fill = Color32::from_rgb(30, 30, 32);
            v.window_fill = Color32::from_rgb(40, 40, 43);
            v.faint_bg_color = Color32::from_rgb(38, 38, 41);
            v.extreme_bg_color = Color32::from_rgb(38, 38, 41);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(56, 56, 60);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(68, 68, 73);
        } else if v.dark_mode {
            v.panel_fill = Color32::from_rgb(39, 39, 39);
            v.window_fill = Color32::from_rgb(44, 44, 44);
            v.faint_bg_color = Color32::from_rgb(50, 50, 50);
            v.extreme_bg_color = Color32::from_rgb(45, 45, 45);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(61, 61, 61);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(69, 69, 69);
        } else {
            v.panel_fill = Color32::from_rgb(249, 249, 250);
            v.window_fill = Color32::WHITE;
            v.faint_bg_color = Color32::WHITE;
            v.extreme_bg_color = Color32::from_rgb(255, 255, 255);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(236, 236, 239);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(228, 228, 232);
        }
    });
}

/// Background of the sidebar and details pane: a shade apart from the main area.
fn side_fill(v: &egui::Visuals) -> Color32 {
    if v.dark_mode && mac() {
        Color32::from_rgb(24, 24, 26)
    } else if v.dark_mode {
        Color32::from_rgb(32, 32, 32)
    } else {
        Color32::from_rgb(243, 243, 243)
    }
}

fn card_stroke(v: &egui::Visuals) -> Color32 {
    if v.dark_mode {
        Color32::from_rgb(64, 64, 64)
    } else {
        Color32::from_rgb(222, 222, 232)
    }
}

impl eframe::App for LauncherApp {
    /// Also called while the window is minimized, when `ui` is not: the queue must go on.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let asked = self.asked.lock().unwrap().take();
        if let Some(updates) = asked {
            show_window(ctx);
            if updates {
                self.view = View::Updates;
                self.query.clear();
                self.selected = None;
            }
        }
        self.close_or_ask(ctx);
        if self.queue.is_empty() {
            return;
        }
        let closing = matches!(self.closing, Closing::AfterThis | Closing::Now);
        let held = closing || self.updates_itself();
        let next = match &*self.loaded.lock().unwrap() {
            Loaded::Ready { catalog, .. } => {
                let db = self.all.lock().unwrap();
                next_job(&mut self.queue, &catalog.apps, &db, held)
            }
            _ => None,
        };
        if let Some((app, op)) = next {
            self.start(ctx, &app, op);
        }
    }

    #[cfg_attr(not(windows), allow(unused_variables))]
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(windows)]
        {
            let color = side_fill(ui.visuals());
            if self.title_bar != Some(color) {
                blend_title_bar(frame, color);
                self.title_bar = Some(color);
            }
        }
        let ctx = ui.ctx().clone();
        self.closing_question(&ctx);
        let mut want_reload = false;
        let mut want_check = false;

        // Keyboard: Ctrl+F or / focuses search, Esc clears search, then closes the page of the app.
        let search_id = egui::Id::unique("search");
        let search_focused = ctx.memory(|m| m.has_focus(search_id));
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                || (!search_focused && i.consume_key(egui::Modifiers::NONE, egui::Key::Slash))
            {
                ctx.memory_mut(|m| m.request_focus(search_id));
            }
            for (key, view) in [
                (egui::Key::Num1, View::Discover),
                (egui::Key::Num2, View::Installed),
                (egui::Key::Num3, View::Updates),
            ] {
                if i.consume_key(egui::Modifiers::COMMAND, key) {
                    self.view = view;
                    self.query.clear();
                    self.selected = None;
                }
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                if !self.query.is_empty() {
                    self.query.clear();
                } else {
                    self.selected = None;
                }
            }
        });

        let loaded = self.loaded.clone();
        let loaded = loaded.lock().unwrap();

        // What the window says about itself: the version on the left, the catalog on the right.
        egui::Panel::bottom("status")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(side_fill(ui.visuals()))
                    .inner_margin(egui::Margin::symmetric(12, 5)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.scope(|ui| {
                        let line = Stroke::new(1.0, card_stroke(ui.visuals()));
                        let w = &mut ui.visuals_mut().widgets;
                        for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
                            state.corner_radius = CornerRadius::same(12);
                            state.bg_stroke = line;
                            state.weak_bg_fill = Color32::TRANSPARENT;
                        }
                        ui.menu_button(
                            RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).small(),
                            |ui| {
                                ui.set_min_width(190.0);
                                ui.hyperlink_to(
                                    "What's new in this version",
                                    concat!(
                                        "https://github.com/SimDamDev/rubigo/releases/tag/v",
                                        env!("CARGO_PKG_VERSION")
                                    ),
                                );
                                ui.hyperlink_to(
                                    "Source code",
                                    "https://github.com/SimDamDev/rubigo",
                                );
                            },
                        );
                    });
                    if let Loaded::Ready { warning: Some(w), .. } = &*loaded {
                        ui.colored_label(ink(ui, AMBER), "Offline: showing the cached catalog")
                            .on_hover_text(w);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.checked.lock().unwrap().1 {
                            ui.spinner();
                        } else if ui
                            .button(icon_text("\u{E72C}", "⟳", "Check for updates"))
                            .on_hover_text("Rubigo also checks by itself every half hour")
                            .clicked()
                        {
                            want_check = true;
                        }
                        let host = Platform::current()
                            .map(Platform::label)
                            .unwrap_or("unsupported OS");
                        ui.weak(format!("· {host} · {}", std::env::consts::ARCH));
                        if let Loaded::Ready { catalog, .. } = &*loaded {
                            match catalog.signature {
                                Some(SignatureStatus::Verified) => {
                                    ui.weak(icon_text("\u{E73E}", "✔", "signed catalog")).on_hover_text(
                                        "index.json carries a valid Rubigo signature",
                                    );
                                }
                                Some(SignatureStatus::Skipped) => {
                                    ui.colored_label(RED, "unsigned catalog").on_hover_text(
                                        "RUBIGO_UNSIGNED_CATALOG is set: the signature was not checked",
                                    );
                                }
                                None => {}
                            }
                        }
                    });
                });
            });

        let catalog = match &*loaded {
            Loaded::Loading => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.centered_and_justified(|ui| ui.add(egui::Spinner::new().size(32.0)));
                });
                return;
            }
            Loaded::Failed(e) => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.3);
                        ui.heading("Could not load the catalog");
                        ui.weak(e);
                        ui.add_space(8.0);
                        if accent_button(ui, "Try again").clicked() {
                            want_reload = true;
                        }
                    });
                });
                drop(loaded);
                if want_reload {
                    self.reload(&ctx);
                }
                return;
            }
            Loaded::Ready { catalog, .. } => catalog,
        };

        let db = self.all.lock().unwrap();
        // Only apps that can be installed here (or already are) are shown at all.
        let shown: Vec<&App> = catalog
            .apps
            .iter()
            .filter(|a| db.apps.contains_key(&a.id) || !install::candidates(a).is_empty())
            .collect();
        // Apps hidden only because a package manager is missing: worth a hint.
        let mut unlock: HashMap<&'static str, usize> = HashMap::new();
        for a in catalog
            .apps
            .iter()
            .filter(|a| !shown.iter().any(|s| s.id == a.id))
        {
            for tool in install::missing_tools(a) {
                *unlock.entry(tool).or_default() += 1;
            }
        }
        // Made for other systems only: not shown, but said.
        let elsewhere: Vec<&App> = catalog
            .apps
            .iter()
            .filter(|a| {
                !db.apps.contains_key(&a.id) && !a.installers.iter().any(|i| i.matches_host())
            })
            .collect();
        let update_count = shown.iter().filter(|a| has_update(a, &db)).count();

        let mut go: Option<View> = None;
        let mut self_update: Option<(String, LauncherFile)> = None;
        egui::Panel::top("nav")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(side_fill(ui.visuals()))
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let discover = matches!(self.view, View::Discover | View::Topic(_));
                    for (view, open, icon, label, n) in [
                        (View::Discover, discover, "\u{E719}", "Discover", 0),
                        (
                            View::Installed,
                            self.view == View::Installed,
                            "\u{E71D}",
                            "Installed",
                            0,
                        ),
                        (
                            View::Updates,
                            self.view == View::Updates,
                            "\u{E896}",
                            "Updates",
                            update_count,
                        ),
                    ] {
                        if tab(ui, open, icon, label, n) {
                            go = Some(view);
                        }
                    }
                    // The search in the middle of the window, like the title bars of Windows 11.
                    let window = ui.max_rect();
                    let width = (window.width() * 0.34).clamp(180.0, 420.0);
                    let left = window.center().x - width / 2.0;
                    ui.add_space((left - ui.cursor().left()).max(16.0));
                    let search = egui::TextEdit::singleline(&mut self.query)
                        .id(search_id)
                        .hint_text(if mac() {
                            "Search apps…   ⌘F"
                        } else {
                            "Search apps…   Ctrl+F"
                        })
                        .margin(vec2(12.0, 6.0))
                        .desired_width(width);
                    let resp = ui.add(search);
                    if resp.changed() && !self.query.is_empty() {
                        self.selected = None;
                    }
                    if !self.query.is_empty()
                        && ui.small_button("✕").on_hover_text("Clear").clicked()
                    {
                        self.query.clear();
                    }
                });
                if let Some(rel) = selfupdate::available(catalog) {
                    ui.add_space(4.0);
                    self_update = rubigo_update(ui, rel, &self.self_job, &self.jobs);
                }
            });

        if let Some((version, file)) = self_update {
            self.update_self(&ctx, version, file);
        }
        // The menu always leads back to the list: it closes the search and the page of the app.
        if let Some(view) = go {
            self.view = view;
            self.query.clear();
            self.selected = None;
        }

        let mut action: Option<(App, Op)> = None;
        let mut launch: Option<String> = None;
        let (mut sheet_action, mut sheet_launch) = (None, None);
        #[cfg(windows)]
        let mut switch_notices = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(24, 18)),
            )
            .show(ui, |ui| {
                let searching = !self.query.trim().is_empty();
                let (title, subtitle) = if searching {
                    (
                        format!("Results for “{}”", self.query.trim()),
                        String::new(),
                    )
                } else {
                    match &self.view {
                        View::Discover => (
                            "Discover".to_owned(),
                            format!(
                                "{} open-source apps that work on this {}{}",
                                shown.len(),
                                this_computer(),
                                match elsewhere.len() {
                                    0 => String::new(),
                                    1 => " · 1 made for other systems is hidden".to_owned(),
                                    n => format!(" · {n} made for other systems are hidden"),
                                }
                            ),
                        ),
                        View::Installed => (
                            "Installed".to_owned(),
                            "The apps of this catalog that are on your computer".to_owned(),
                        ),
                        View::Updates => (
                            "Updates".to_owned(),
                            match update_count {
                                0 => "Everything is up to date".to_owned(),
                                1 => "1 app has a newer version".to_owned(),
                                n => format!("{n} apps have a newer version"),
                            },
                        ),
                        View::Topic(id) => catalog
                            .topics
                            .iter()
                            .find(|t| &t.id == id)
                            .map(|t| (t.name.clone(), t.description.clone()))
                            .unwrap_or_default(),
                    }
                };
                let mut apps: Vec<&App> = shown
                    .iter()
                    .copied()
                    .filter(|a| {
                        // A search looks through everything; otherwise the view filters.
                        searching
                            || match &self.view {
                                View::Discover => true,
                                View::Installed => db.apps.contains_key(&a.id),
                                View::Updates => has_update(a, &db),
                                View::Topic(t) => a.topics.iter().any(|x| x == t),
                            }
                    })
                    .filter(|a| a.matches_query(self.query.trim()))
                    .collect();

                ui.label(RichText::new(title).font(semibold(26.0)).strong());
                if !subtitle.is_empty() {
                    ui.weak(subtitle);
                }
                if !searching && matches!(self.view, View::Discover | View::Topic(_)) {
                    ui.add_space(8.0);
                    if let Some(view) = topic_row(ui, catalog, &shown, &self.view) {
                        self.view = view;
                        self.selected = None;
                    }
                }
                if !searching && self.view == View::Updates {
                    #[cfg(windows)]
                    {
                        let state = *self.notices.lock().unwrap();
                        let mut on = state.unwrap_or(false);
                        ui.add_space(6.0);
                        let clicked = ui
                            .add_enabled(
                                state.is_some(),
                                egui::Checkbox::new(&mut on, "Tell me, even when Rubigo is closed"),
                            )
                            .on_hover_text(
                                "Windows starts Rubigo for a moment every 6 hours to read the \
                                 catalog. It installs nothing.",
                            )
                            .clicked();
                        if clicked {
                            switch_notices = Some(on);
                        }
                    }
                    let advices = notify::advices(shown.iter().copied(), &db);
                    for (_, a) in &advices {
                        if matches!(a.kind, Kind::Wait | Kind::Blocked) {
                            ui.add_space(4.0);
                            ui.colored_label(ink(ui, AMBER), a.line());
                        }
                    }
                    if !self.queue.is_empty() {
                        ui.add_space(6.0);
                        if ui
                            .button("Stop after this one")
                            .on_hover_text(format!("{} still waiting", self.queue.len()))
                            .clicked()
                        {
                            self.queue.retain(|_, _| false);
                        }
                    }
                    let setup = (self.jobs.lock().unwrap().values()).find_map(|j| j.setup.clone());
                    if let Some(stop) = setup {
                        ui.add_space(6.0);
                        let name = running_app(catalog, &self.jobs);
                        waiting_line(ui, name.as_deref().unwrap_or("an app"), &stop);
                    }
                    if let Some(line) = self.queue.summary() {
                        ui.add_space(6.0);
                        ui.label(line);
                    }
                } else if searching || self.view != View::Installed {
                    // What the user already has is never hidden from its own page.
                    maturity_filter(ui, &apps, &mut self.hidden);
                    apps.retain(|a| {
                        a.maturity
                            .as_ref()
                            .is_none_or(|m| !self.hidden.contains(&m.level))
                    });
                }
                ui.add_space(12.0);

                if apps.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.25);
                        if !self.hidden.is_empty()
                            && (searching || !matches!(self.view, View::Installed | View::Updates))
                        {
                            ui.label(RichText::new("Your filters hide everything here").size(17.0));
                            ui.add_space(6.0);
                            if accent_button(ui, "Show all").clicked() {
                                self.hidden.clear();
                            }
                        } else if searching {
                            ui.label(RichText::new("No apps match your search").size(17.0));
                            for a in elsewhere
                                .iter()
                                .filter(|a| a.matches_query(self.query.trim()))
                                .take(5)
                            {
                                ui.weak(format!(
                                    "{} exists, but only for {}",
                                    a.name,
                                    platform_names(a)
                                ));
                            }
                        } else if self.view == View::Updates {
                            ui.label(
                                RichText::new(icon_text(
                                    "\u{E73E}",
                                    "✔",
                                    "Everything is up to date",
                                ))
                                .size(17.0),
                            );
                        } else if self.view == View::Installed {
                            ui.label(RichText::new("Nothing installed yet").size(17.0));
                            ui.add_space(6.0);
                            if accent_button(ui, "Browse apps").clicked() {
                                self.view = View::Discover;
                            }
                        } else {
                            ui.weak("No apps here.");
                        }
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let width = ui.available_width();
                        let cols = (((width + GAP) / (CARD_MIN_WIDTH + GAP)) as usize).max(1);
                        let card_w = (width - GAP * (cols - 1) as f32) / cols as f32;
                        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                        // On the page of the updates, what Rubigo checked comes first, and what it
                        // did not check stays apart.
                        let updates = !searching && self.view == View::Updates;
                        let mut groups = vec![("", std::mem::take(&mut apps))];
                        if updates {
                            let advices = notify::advices(shown.iter().copied(), &db);
                            let kind = |app: &&App| {
                                let found = advices.iter().find(|(id, _)| *id == app.id);
                                found.map(|(_, a)| a.kind)
                            };
                            let (winget, mut own): (Vec<&App>, Vec<&App>) = (groups.remove(0).1)
                                .into_iter()
                                .partition(|a| kind(a) == Some(Kind::Winget));
                            // A fixed flaw goes before everything else. The sort keeps the names.
                            own.sort_by_key(kind);
                            groups.push(("Checked by Rubigo", own));
                            groups.push(("Checked by winget, not by Rubigo", winget));
                            groups.retain(|(_, apps)| !apps.is_empty());
                        }
                        for (n, (title, mut apps)) in groups.into_iter().enumerate() {
                            if updates {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(title).font(semibold(17.0)).strong());
                                    if self.queue.is_empty() {
                                        let text = match apps.len() {
                                            1 => "Update it".to_owned(),
                                            n => format!("Update these {n}"),
                                        };
                                        // One coloured button on the page: the first group.
                                        let all = match n {
                                            0 => accent_button(ui, &text),
                                            _ => outline_button(ui, &text),
                                        };
                                        if all.clicked() {
                                            for app in &apps {
                                                self.queue.push(&app.id, Op::Update);
                                            }
                                        }
                                    }
                                });
                            }
                            // The open app takes the whole width, in place of its row; the other apps
                            // of that row move below it.
                            let open = self
                                .selected
                                .as_ref()
                                .and_then(|id| apps.iter().position(|a| &a.id == id));
                            let above = open.map_or(apps.len(), |i| i / cols * cols);
                            let app = open.map(|i| apps.remove(i));
                            let (above, below) = apps.split_at(above);
                            let mut clicked = None;
                            let mut tiles = |ui: &mut egui::Ui, apps: &[&App]| {
                                for row in apps.chunks(cols) {
                                    ui.horizontal(|ui| {
                                        for app in row {
                                            let size = vec2(card_w, CARD_HEIGHT);
                                            if card(
                                                ui,
                                                app,
                                                catalog,
                                                size,
                                                updates,
                                                &db,
                                                &self.jobs,
                                                &mut action,
                                                &mut launch,
                                            ) {
                                                clicked = Some(app.id.clone());
                                            }
                                        }
                                    });
                                }
                            };
                            tiles(ui, above);
                            let page = app.map(|app| {
                                sheet(
                                    ui,
                                    app,
                                    catalog,
                                    &db,
                                    &self.jobs,
                                    &mut sheet_action,
                                    &mut sheet_launch,
                                )
                            });
                            tiles(ui, below);
                            if let Some((rect, close)) = page {
                                if std::mem::take(&mut self.opened) {
                                    // The top matters most when the page is taller than the window.
                                    let height = rect.height().min(ui.clip_rect().height());
                                    let seen =
                                        Rect::from_min_size(rect.min, vec2(rect.width(), height));
                                    ui.scroll_to_rect(seen, None);
                                }
                                if close {
                                    self.selected = None;
                                }
                            }
                            if clicked.is_some() {
                                self.selected = clicked;
                                self.opened = true;
                                ui.data_mut(|d| d.remove::<String>(asked_to_remove()));
                            }
                        }
                        let mut tools: Vec<_> = unlock.iter().collect();
                        tools.sort();
                        for (tool, n) in tools {
                            hint_box(
                                ui,
                                &format!("Install {} to get {n} more apps.", tool_name(tool)),
                            );
                        }
                        ui.add_space(8.0);
                    });
            });

        // Toasts, bottom right, for a few seconds each.
        {
            let mut toasts = self.toasts.lock().unwrap();
            toasts.retain(|t| t.shown.elapsed() < t.stay);
            if !toasts.is_empty() {
                egui::Area::new(egui::Id::unique("toasts"))
                    .anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -18.0))
                    .order(egui::Order::Foreground)
                    .show(&ctx, |ui| {
                        for t in toasts.iter() {
                            egui::Frame::popup(ui.style())
                                .corner_radius(10)
                                .inner_margin(egui::Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let (icon, color) =
                                            if t.ok { ("✔", GREEN) } else { ("✕", RED) };
                                        ui.colored_label(color, RichText::new(icon).strong());
                                        ui.label(&t.text);
                                    });
                                });
                        }
                    });
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        let action = action.or(sheet_action);
        let launch = launch.or(sheet_launch);
        // What failed may have been done since by other means: then the failure is history.
        forget_done(&mut self.jobs.lock().unwrap(), &shown, &db);
        if let Some((app, op)) = action {
            self.queue.push(&app.id, op);
        }
        if self.queue.ready() {
            // `logic` starts the first one. The end of each one asks for the next.
            ctx.request_repaint();
        }
        let launch_result = launch.and_then(|id| {
            let rec = db.apps.get(&id)?;
            let name = shown.iter().find(|a| a.id == id).map(|a| a.name.clone());
            Some((install::launch(rec), name.unwrap_or(id)))
        });
        drop(db);
        drop(loaded);
        if let Some((Err(e), name)) = launch_result {
            self.toast(format!("Could not open {name}: {e:#}"), false);
        }
        #[cfg(windows)]
        if let Some(on) = switch_notices {
            self.set_notices(&ctx, on);
        }
        if want_reload {
            self.reload(&ctx);
        }
        // The user may come back from the Windows settings, or from a setup program.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.focused {
            self.rescan(&ctx);
        }
        self.focused = focused;
        let since = self.checked.lock().unwrap().0.elapsed();
        if want_check || since >= CHECK_EVERY {
            self.check(&ctx, want_check);
        }
        ctx.request_repaint_after(CHECK_EVERY.saturating_sub(since));
    }
}

/// "Windows PC", "Mac" or "Linux computer".
fn this_computer() -> &'static str {
    match Platform::current() {
        Some(Platform::Windows) => "Windows PC",
        Some(Platform::Macos) => "Mac",
        Some(Platform::Linux) => "Linux computer",
        None => "computer",
    }
}

fn platform_names(app: &App) -> String {
    let names: Vec<_> = app.platforms().iter().map(|p| p.label()).collect();
    names.join(", ")
}

fn tool_name(tool: &str) -> &str {
    match tool {
        "flatpak" => "Flatpak",
        "winget" => "winget",
        "brew" => "Homebrew",
        t => t,
    }
}

/// A page in the bar at the top: its name, how many things wait there, a line under the open one.
fn tab(ui: &mut egui::Ui, open: bool, icon: &str, label: &str, n: usize) -> bool {
    let v = ui.visuals().clone();
    let color = if open {
        v.strong_text_color()
    } else {
        v.text_color()
    };
    let font = if open {
        semibold(14.0)
    } else {
        FontId::proportional(14.0)
    };
    let text = ui.painter().layout_no_wrap(
        match icon_font() {
            Some(_) => format!("{icon}   {label}"),
            None => label.to_owned(),
        },
        font,
        color,
    );
    let count = (n > 0).then(|| {
        ui.painter()
            .layout_no_wrap(n.to_string(), semibold(11.5), Color32::BLACK)
    });
    let badge = count.as_ref().map_or(0.0, |c| c.size().x + 12.0);
    let width = text.size().x + 24.0 + if n > 0 { badge + 6.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, open, label));
    let painter = ui.painter();
    if resp.hovered() || resp.has_focus() || (open && mac()) {
        painter.rect_filled(
            rect.shrink2(vec2(0.0, 3.0)),
            5,
            v.widgets.inactive.weak_bg_fill,
        );
    }
    let mid = rect.center().y;
    let size = text.size();
    painter.galley(pos2(rect.left() + 12.0, mid - size.y / 2.0), text, color);
    if let Some(count) = count {
        let left = rect.left() + 12.0 + size.x + 6.0;
        let pill = Rect::from_min_size(pos2(left, mid - 8.0), vec2(badge, 16.0));
        painter.rect_filled(pill, 8, AMBER);
        painter.galley(pill.center() - count.size() / 2.0, count, Color32::BLACK);
    }
    if open && !mac() {
        let line = Rect::from_center_size(
            pos2(rect.left() + 12.0 + size.x / 2.0, rect.bottom() - 2.5),
            vec2(18.0, 3.0),
        );
        painter.rect_filled(line, 2, accent(&v));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// The categories, side by side. Returns the page of the one that was clicked; the open one leads
/// back to all the apps.
fn topic_row(ui: &mut egui::Ui, catalog: &Catalog, shown: &[&App], view: &View) -> Option<View> {
    let mut go = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for t in &catalog.topics {
            let n = shown.iter().filter(|a| a.topics.contains(&t.id)).count();
            if n == 0 {
                continue;
            }
            let open = matches!(view, View::Topic(id) if id == &t.id);
            let v = ui.visuals();
            let (fill, line) = if open {
                (accent(v).gamma_multiply(0.25), accent(v))
            } else {
                (v.faint_bg_color, card_stroke(v))
            };
            let mut text = egui::text::LayoutJob::default();
            let font = FontId::proportional(13.0);
            text.append(
                &t.name,
                0.0,
                TextFormat::simple(font.clone(), v.text_color()),
            );
            text.append(
                &n.to_string(),
                7.0,
                TextFormat::simple(font, v.weak_text_color()),
            );
            let button = egui::Button::new(text)
                .fill(fill)
                .stroke(Stroke::new(1.0, line));
            let clicked = ui
                .add(button)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();
            if clicked {
                go = Some(match open {
                    true => View::Discover,
                    false => View::Topic(t.id.clone()),
                });
            }
        }
    });
    go
}

fn hint_box(ui: &mut egui::Ui, text: &str) -> egui::Response {
    egui::Frame::new()
        .fill(ui.visuals().widgets.inactive.weak_bg_fill)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).small());
        })
        .response
}

/// "A new Rubigo is here", above the menu. Returns the file to install once the button is clicked.
fn rubigo_update(
    ui: &mut egui::Ui,
    rel: &LauncherRelease,
    self_job: &Mutex<Option<Job>>,
    jobs: &Mutex<HashMap<String, Job>>,
) -> Option<(String, LauncherFile)> {
    let mut start = None;
    let color = accent(ui.visuals());
    egui::Frame::new()
        .fill(color.gamma_multiply(0.16))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("Rubigo {} is available", rel.version)).strong());
            let job = self_job.lock().unwrap();
            if let Some(job) = job.as_ref().filter(|j| j.running) {
                ui.add(egui::ProgressBar::new(job.progress.unwrap_or(0.0)).show_percentage());
                return;
            }
            if let Some(err) = job.as_ref().and_then(|j| j.error.as_ref()) {
                ui.colored_label(RED, RichText::new(err).small());
            }
            let Some(file) = selfupdate::setup_for(rel) else {
                catalog_link(ui, "Download it", &rel.page);
                return;
            };
            // Closing now would cut an installation in two.
            let busy = jobs.lock().unwrap().values().any(Job::busy);
            let clicked = ui
                .add_enabled_ui(!busy, |ui| accent_button(ui, "Update and restart"))
                .inner
                .on_disabled_hover_text("Wait for the current installation to finish")
                .clicked();
            if clicked {
                start = Some((rel.version.clone(), file.clone()));
            }
        });
    ui.add_space(6.0);
    start
}

fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let color = accent(ui.visuals());
    ui.add(
        egui::Button::new(RichText::new(text).color(text_on(color)).strong())
            .fill(color)
            .corner_radius(round())
            .min_size(vec2(84.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn plain_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let line = card_stroke(ui.visuals());
    ui.add(
        egui::Button::new(text)
            .stroke(Stroke::new(1.0, line))
            .min_size(vec2(76.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn outline_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let color = accent(ui.visuals());
    ui.add(
        egui::Button::new(RichText::new(text).color(color).strong())
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, color))
            .corner_radius(round())
            .min_size(vec2(72.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// "Proven" or "Early", with what it means on hover. False when there is nothing to show.
fn maturity_chip(ui: &mut egui::Ui, maturity: Option<&Maturity>, full: bool) -> bool {
    let Some((m, label)) = maturity.and_then(|m| Some((m, m.label()?))) else {
        return false;
    };
    let color = match m.level.as_str() {
        "proven" => GREEN,
        "early" => AMBER,
        _ => RED,
    };
    let text = match full {
        true => format!("{label} · since {}", m.since),
        false => label.to_owned(),
    };
    chip(ui, &text, color).on_hover_text(format!("{} Since {}.", m.meaning(), m.since));
    true
}

/// One button per maturity found in `apps`, with its count. A click hides those apps, or shows them
/// again.
fn maturity_filter(ui: &mut egui::Ui, apps: &[&App], hidden: &mut HashSet<String>) {
    let kinds: Vec<_> = [
        ("proven", "Proven", GREEN),
        ("early", "Early", AMBER),
        ("sleeping", "Sleeping", RED),
    ]
    .into_iter()
    .filter_map(|(level, label, color)| {
        let n = apps
            .iter()
            .filter(|a| a.maturity.as_ref().is_some_and(|m| m.level == level))
            .count();
        (n > 0).then_some((level, label, color, n))
    })
    .collect();
    if kinds.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for (level, label, color, n) in kinds {
            let on = !hidden.contains(level);
            let weak = ui.visuals().weak_text_color();
            let (text, fill, line) = if on {
                (ink(ui, color), color.gamma_multiply(0.16), color)
            } else {
                (weak, Color32::TRANSPARENT, weak.gamma_multiply(0.5))
            };
            let mark = match on {
                true => icon_text("\u{E73E}", "✔", ""),
                false => String::new(),
            };
            let resp = ui
                .add(
                    egui::Button::new(RichText::new(format!("{mark}{label}  {n}")).color(text))
                        .fill(fill)
                        .stroke(Stroke::new(1.0, line))
                        .corner_radius(round())
                        .min_size(vec2(72.0, 28.0)),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(if on {
                    "Click to hide them"
                } else {
                    "Click to show them"
                });
            if resp.clicked() && !hidden.remove(level) {
                hidden.insert(level.to_owned());
            }
        }
    });
}

/// A small rounded label, tinted with `color`.
fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    // Measured before it takes its place: a wrapped row then moves it whole to the next line.
    let pad = vec2(8.0, 2.0);
    let text =
        ui.painter()
            .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), ink(ui, color));
    let (rect, resp) = ui.allocate_exact_size(text.size() + pad * 2.0, Sense::hover());
    ui.painter()
        .rect_filled(rect, 4, color.gamma_multiply(0.16));
    ui.painter().galley(rect.min + pad, text, color);
    resp
}

fn topic_name<'a>(catalog: &'a Catalog, id: &'a str) -> &'a str {
    catalog
        .topics
        .iter()
        .find(|t| t.id == id)
        .map_or(id, |t| t.name.as_str())
}

/// Text cut to `rows` lines with an ellipsis.
fn clamped(ui: &egui::Ui, text: &str, rows: usize, size: f32, color: Color32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        FontId::proportional(size),
        color,
        ui.available_width(),
    );
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

/// The version to show on the tile: the installed one, else the one the catalog installs here, else
/// the last release. None for an app that only its package manager knows.
fn card_version<'a>(app: &'a App, db: &'a Db) -> Option<&'a str> {
    let installed = db.apps.get(&app.id).and_then(|rec| rec.version.as_deref());
    let pinned = || {
        install::candidates(app)
            .into_iter()
            .find_map(|i| match &i.kind {
                InstallerKind::Download(d) => d.version.as_deref(),
                _ => None,
            })
    };
    let version = installed
        .or_else(pinned)
        .or_else(|| app.releases.first().map(|r| r.version.as_str()))?;
    // "artcraft-v0.41.1" -> "0.41.1"
    let start = version.find(|c: char| c.is_ascii_digit())?;
    Some(&version[start..])
}

/// One app tile in the grid. With `updates`, it says what changes and what to do. Returns true when the tile itself (not a button) was clicked.
#[allow(clippy::too_many_arguments)]
fn card(
    ui: &mut egui::Ui,
    app: &App,
    catalog: &Catalog,
    size: Vec2,
    updates: bool,
    db: &Db,
    jobs: &Mutex<HashMap<String, Job>>,
    action: &mut Option<(App, Op)>,
    launch: &mut Option<String>,
) -> bool {
    // Allocate (and sense) the tile before adding its widgets, so the buttons inside stay on
    // top and keep their own clicks.
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let v = ui.visuals().clone();
    let advice = match db.apps.get(&app.id) {
        Some(rec) if updates => notify::advise(app, rec),
        _ => None,
    };
    let hovered = ui.rect_contains_pointer(rect);
    let stroke = if hovered {
        Stroke::new(1.0, accent(&v).gamma_multiply(0.7))
    } else {
        Stroke::new(1.0, card_stroke(&v))
    };
    let fill = if hovered {
        v.faint_bg_color.lerp_to_gamma(accent(&v), 0.04)
    } else {
        v.faint_bg_color
    };
    ui.painter()
        .rect(rect, round_card(), fill, stroke, StrokeKind::Inside);

    let inner = rect.shrink(14.0);
    // Children, not scopes: a scope would move the cursor back inside the tile, and the next tile
    // would touch this one.
    let top = UiBuilder::new()
        .max_rect(inner)
        .layout(Layout::top_down(Align::Min));
    {
        let ui = &mut ui.new_child(top);
        ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
        ui.horizontal(|ui| {
            icon(ui, app, 48.0);
            ui.vertical(|ui| {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    // The version first, on the right: a long name is cut, never the version.
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(version) = card_version(app, db)
                            && advice.is_none()
                        {
                            ui.weak(RichText::new(version).small());
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&app.name).font(semibold(15.0)).strong(),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
                if let Some(a) = &advice {
                    let old = card_version(app, db).unwrap_or("?");
                    let text = format!("{} → {}", notify::short(old), notify::short(&a.version));
                    ui.add(egui::Label::new(RichText::new(text).size(14.0)).truncate())
                        .on_hover_text(format!("{old} → {}", a.version));
                    return;
                }
                let by = if app.developer.is_empty() {
                    app.license.clone()
                } else {
                    format!("{} · {}", app.developer, app.license)
                };
                ui.add(egui::Label::new(RichText::new(by).small().weak()).truncate());
            });
        });
        ui.add_space(4.0);
        let summary = clamped(ui, &app.summary, 2, 13.0, v.text_color());
        ui.add(egui::Label::new(summary).selectable(false));
    }

    let bottom = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 28.0), inner.max);
    let foot = UiBuilder::new()
        .max_rect(bottom)
        .layout(Layout::left_to_right(Align::Center));
    {
        let ui = &mut ui.new_child(foot);
        let (failed, unsure) = (jobs.lock().unwrap().get(&app.id))
            .map_or((false, false), |j| (j.failed(), j.failed() && j.unsure));
        if unsure {
            chip(ui, "To check, see why", AMBER);
        } else if failed {
            chip(ui, "Failed, see why", RED);
        } else if let Some(a) = &advice {
            match a.kind {
                Kind::Fix => ui.colored_label(ink(ui, RED), "Fixes a security flaw"),
                Kind::Update => {
                    ui.colored_label(ink(ui, GREEN), icon_text("\u{E73E}", "✔", a.what_to_do()))
                }
                _ => ui.weak("Not checked by Rubigo"),
            };
        } else if app.flaws.iter().any(Flaw::serious) {
            chip(ui, "⚠ Security flaw", RED);
        } else if let Some(p) = app.problems_here().first() {
            let (text, color) = match p.broken() {
                true => ("May not work here", RED),
                false => ("Known problem", AMBER),
            };
            chip(ui, text, color).on_hover_text(&p.text);
        } else if maturity_chip(ui, app.maturity.as_ref(), false) {
            // Said it all: no room for more next to Open and Update.
        } else if let Some(t) = app.topics.first()
                // Open and Update need the room of a long topic name.
                && !has_update(app, db)
        {
            chip(ui, topic_name(catalog, t), v.weak_text_color());
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let busy = jobs.lock().unwrap().get(&app.id).is_some_and(Job::busy);
            if advice.is_none() || busy {
                action_buttons(ui, app, db, jobs, action, launch, false);
            } else if plain_button(ui, "Update").clicked() {
                // The coloured button of this page is the one above the group.
                *action = Some((app.clone(), Op::Update));
            }
        });
    }

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Where the window keeps the app whose removal waits for a yes.
fn asked_to_remove() -> egui::Id {
    egui::Id::unique("asked to remove")
}

/// The page of an app, as wide as the list and inside it. Returns its place, and true when the user
/// closes it.
fn sheet(
    ui: &mut egui::Ui,
    app: &App,
    catalog: &Catalog,
    db: &Db,
    jobs: &Mutex<HashMap<String, Job>>,
    action: &mut Option<(App, Op)>,
    launch: &mut Option<String>,
) -> (Rect, bool) {
    let v = ui.visuals().clone();
    let mut close = false;
    let frame = egui::Frame::new()
        .fill(v.faint_bg_color.lerp_to_gamma(accent(&v), 0.06))
        .stroke(Stroke::new(2.0, accent(&v)))
        .corner_radius(round_card())
        .inner_margin(egui::Margin::same(16));
    let place = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        ui.horizontal(|ui| {
            icon(ui, app, 64.0);
            ui.add_space(4.0);
            // The buttons first, on the right: a long name is cut, never a button.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                close = ui
                    .button("✕")
                    .on_hover_text("Close this page (Esc)")
                    .clicked();
                action_buttons(ui, app, db, jobs, action, launch, true);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.add_space(6.0);
                    let name = RichText::new(&app.name).font(semibold(22.0)).strong();
                    ui.add(egui::Label::new(name).truncate());
                    ui.label(&app.summary);
                });
            });
        });
        job_error(ui, app, jobs, action);
        if !app.flaws.is_empty() {
            ui.add_space(4.0);
            known_flaws(ui, app);
        }
        for p in app.problems_here() {
            ui.add_space(4.0);
            known_problem(ui, p);
        }
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        let installed = db.apps.contains_key(&app.id);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            ui.columns(2, |cols| {
                // Columns stretch their text to the full width: a plain layout does not.
                let plain = Layout::top_down(Align::Min);
                cols[0].with_layout(plain, |ui| verdict(ui, app, db));
                // Who has the app wants to know what changes; who does not, what it is.
                cols[1].with_layout(plain, |ui| match installed && !app.releases.is_empty() {
                    true => news(ui, app),
                    false => about(ui, app),
                });
            });
        });
        ui.add_space(4.0);
        if !app.releases.is_empty() {
            egui::CollapsingHeader::new("All the changes")
                .id_salt(("changes", &app.id))
                .show(ui, |ui| whats_new(ui, app, db));
        }
        egui::CollapsingHeader::new("Details")
            .id_salt(("details", &app.id))
            .show(ui, |ui| {
                if installed && !app.releases.is_empty() {
                    about(ui, app);
                    ui.add_space(4.0);
                }
                information(ui, app, db);
            });
        job_log(ui, app, jobs);

        ui.add_space(4.0);
        let busy = jobs.lock().unwrap().get(&app.id).is_some_and(Job::busy);
        let mut ask = false;
        ui.horizontal(|ui| {
            maturity_chip(ui, app.maturity.as_ref(), true);
            for t in &app.topics {
                chip(ui, topic_name(catalog, t), accent(&v));
            }
            catalog_link(ui, "Website", &app.homepage);
            catalog_link(ui, "Source code", &app.source_code);
            if installed && !busy {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let text = RichText::new("Remove…").color(ink(ui, RED));
                    ask = ui
                        .add(egui::Button::new(text).frame(false))
                        .on_hover_text("Rubigo asks first")
                        .clicked();
                });
            }
        });
        if ask {
            ui.data_mut(|d| d.insert_temp(asked_to_remove(), app.id.clone()));
        }
        let asked = ui.data(|d| d.get_temp::<String>(asked_to_remove()));
        if installed && !busy && asked.as_ref() == Some(&app.id) {
            confirm_remove(ui, app, action);
        }
    });
    (place.response.rect, close)
}

/// One wrong click must not take an app away.
fn confirm_remove(ui: &mut egui::Ui, app: &App, action: &mut Option<(App, Op)>) {
    let red = ink(ui, RED);
    // One line high: alone, this layout would take the rest of the window.
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let keep = plain_button(ui, "Keep it").clicked();
            let text = RichText::new(format!("Remove {}", app.name)).color(red);
            let button = egui::Button::new(text)
                .corner_radius(round())
                .stroke(Stroke::new(1.0, red))
                .fill(Color32::TRANSPARENT)
                .min_size(vec2(72.0, 28.0));
            let remove = ui.add(button).clicked();
            ui.label("Remove it from this computer?");
            if remove {
                *action = Some((app.clone(), Op::Remove));
            }
            if keep || remove {
                ui.data_mut(|d| d.remove::<String>(asked_to_remove()));
            }
        });
    });
}

/// What to do with this app, and why: only what the catalog really knows.
fn verdict(ui: &mut egui::Ui, app: &App, db: &Db) {
    let rec = db.apps.get(&app.id);
    let advice = rec.and_then(|r| notify::advise(app, r));
    let runs = !install::candidates(app).is_empty();
    let (text, color) = match (&advice, rec) {
        (Some(a), _) => (
            a.what_to_do().to_owned(),
            match a.kind {
                Kind::Fix => RED,
                Kind::Update => GREEN,
                Kind::Wait | Kind::Blocked | Kind::Winget => AMBER,
            },
        ),
        (None, Some(_)) => ("Installed".to_owned(), GREEN),
        (None, None) if runs => match app.problems_here().first() {
            Some(p) if p.broken() => (format!("May not work on this {}", this_computer()), RED),
            Some(_) => (
                format!("Works on this {}, with a known problem", this_computer()),
                AMBER,
            ),
            None => (format!("Works on this {}", this_computer()), GREEN),
        },
        (None, None) => (format!("Made for {}", platform_names(app)), AMBER),
    };
    let text = match color == GREEN {
        true => icon_text("\u{E73E}", "✔", &text),
        false => text,
    };
    ui.label(RichText::new(text).size(16.0).color(ink(ui, color)));

    // winget checked its version, and Wait and Blocked are about one that is not on offer.
    if matches!(&advice, Some(a) if !matches!(a.kind, Kind::Fix | Kind::Update)) {
        return;
    }
    if let Some(c) = &app.certified {
        ui.label(format!("The exact file was checked on {}", c.date))
            .on_hover_text("Its SHA-256 is in the signed catalog");
    }
    if let Some((text, hover)) = flaws_line(app) {
        ui.label(text).on_hover_text(hover);
    }
}

/// What the catalog knows of the published flaws, in one line and its hover text.
fn flaws_line(app: &App) -> Option<(&'static str, &'static str)> {
    if app.flaws_unchecked {
        return Some((
            "Published security flaws: not all checked for this version",
            "The description of the app says more",
        ));
    }
    // The catalog asks GitHub for the flaws of these projects: silence about the others.
    let asked = app.certified.is_some() && app.source_code.starts_with("https://github.com/");
    (asked && app.flaws.is_empty()).then_some((
        "No published security flaw found",
        "It does not prove that the app is safe",
    ))
}

/// The three first changes of the last version.
fn news(ui: &mut egui::Ui, app: &App) {
    let Some(rel) = app.releases.first() else {
        return;
    };
    ui.label(RichText::new(format!("What's new in {}", rel.label())).font(semibold(15.0)));
    let points: Vec<&str> = rel
        .notes
        .lines()
        .filter_map(|l| l.strip_prefix("• "))
        .collect();
    let lines = match points.is_empty() {
        true => rel.notes.lines().filter(|l| !l.trim().is_empty()).collect(),
        false => points,
    };
    for line in lines.into_iter().take(3) {
        ui.add(egui::Label::new(line).truncate());
    }
}

fn about(ui: &mut egui::Ui, app: &App) {
    for para in app.description.split("\n\n").map(str::trim) {
        if !para.is_empty() {
            ui.label(para);
        }
    }
}

fn job_error(
    ui: &mut egui::Ui,
    app: &App,
    jobs: &Mutex<HashMap<String, Job>>,
    action: &mut Option<(App, Op)>,
) {
    if let Some(job) = jobs.lock().unwrap().get(&app.id)
        && let Some(err) = &job.error
        && !job.running
    {
        ui.add_space(6.0);
        let color = if job.unsure { AMBER } else { RED };
        egui::Frame::new()
            .fill(color.gamma_multiply(0.14))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(ink(ui, color), err);
                if job.in_use
                    && accent_button(ui, "Close it and update")
                        .on_hover_text("The app closes, updates and opens again")
                        .clicked()
                {
                    *action = Some((app.clone(), Op::CloseAndUpdate));
                }
            });
    }
}

fn information(ui: &mut egui::Ui, app: &App, db: &Db) {
    egui::Grid::new("meta")
        .num_columns(2)
        .spacing([14.0, 6.0])
        .show(ui, |ui| {
            ui.weak("License");
            ui.label(&app.license);
            ui.end_row();
            ui.weak("Platforms");
            ui.label(platform_names(app));
            ui.end_row();
            if app
                .installers
                .iter()
                .any(|i| matches!(i.kind, InstallerKind::Download(_)))
            {
                ui.weak("Downloads");
                match &app.certified {
                    Some(c) => ui
                        .label(format!("pinned release, checked {}", c.date))
                        .on_hover_text(
                            "The exact files and their SHA-256 are in the signed catalog",
                        ),
                    None => ui
                        .label("latest upstream release at install time")
                        .on_hover_text(
                            "Not pinned in the catalog: strict mode refuses this install",
                        ),
                };
                ui.end_row();
            }
            if let Some(rec) = db.apps.get(&app.id) {
                ui.weak("Installed via");
                ui.label(&rec.method);
                ui.end_row();
                if let Some(v) = &rec.version {
                    ui.weak("Version");
                    ui.label(v);
                    ui.end_row();
                }
                if let Some(inst) = install::update_for(app, rec) {
                    ui.weak("Update");
                    ui.colored_label(accent(ui.visuals()), install::new_version(inst, rec));
                    ui.end_row();
                }
            } else if let Some(inst) = install::candidates(app).first() {
                ui.weak("Installs via");
                ui.label(inst.kind.label());
                ui.end_row();
            }
        });
}

fn job_log(ui: &mut egui::Ui, app: &App, jobs: &Mutex<HashMap<String, Job>>) {
    if let Some(job) = jobs.lock().unwrap().get(&app.id)
        && !job.log.is_empty()
    {
        ui.add_space(10.0);
        egui::CollapsingHeader::new("Log")
            .id_salt(("log", &app.id))
            .default_open(job.running)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &job.log {
                            ui.monospace(line);
                        }
                    });
            });
    }
}

/// "2 serious security flaws known in version 3.6.1."
fn flaws_title(flaws: &[Flaw]) -> String {
    let serious = flaws.iter().filter(|f| f.serious()).count();
    let (n, kind) = match serious {
        0 => (flaws.len(), ""),
        n => (n, "serious "),
    };
    let mut versions: Vec<&str> = Vec::new();
    for v in flaws.iter().flat_map(|f| &f.versions) {
        if !versions.contains(&v.as_str()) {
            versions.push(v);
        }
    }
    format!(
        "{n} {kind}security flaw{} known in version {}",
        if n == 1 { "" } else { "s" },
        versions.join(", ")
    )
}

/// The published flaws of the versions on offer, above everything the user reads before
/// installing.
fn known_flaws(ui: &mut egui::Ui, app: &App) {
    let color = if app.flaws.iter().any(Flaw::serious) {
        RED
    } else {
        ui.visuals().warn_fg_color
    };
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!("⚠ {}", flaws_title(&app.flaws)))
                    .strong()
                    .color(color),
            );
            ui.label(if app.flaws.iter().any(|f| f.fixed.is_none()) {
                "Not all of them have a fixed version yet. Until then, open only files you \
                 trust with this app, or choose another one."
            } else {
                "A fixed version exists: install it as soon as it is offered here."
            });
            egui::CollapsingHeader::new("Published advisories")
                .id_salt(("flaws", &app.id))
                .show(ui, |ui| {
                    for f in &app.flaws {
                        flaw_line(ui, f);
                    }
                });
        });
}

/// A known problem of the app on this computer. The user can install the app anyway.
fn known_problem(ui: &mut egui::Ui, p: &Problem) {
    let (title, color) = match p.broken() {
        true => ("Known problem: this app may not work on this computer", RED),
        false => (
            "Known problem: part of this app may not work on this computer",
            AMBER,
        ),
    };
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(ink(ui, color)));
            ui.label(&p.text);
            ui.horizontal_wrapped(|ui| {
                if !p.url.is_empty() {
                    catalog_link(ui, "Follow this problem", &p.url);
                }
                ui.weak("Not a security flaw");
                if !p.date.is_empty() {
                    ui.weak(format!("· checked on {}", p.date));
                }
            });
        });
}

/// What the flaw is stays on the advisory page: the user needs to know what to do about it.
fn flaw_line(ui: &mut egui::Ui, f: &Flaw) {
    ui.horizontal_wrapped(|ui| {
        catalog_link(ui, &f.id, &f.url);
        ui.weak(format!("{} · {}", f.severity, f.date));
        if let Some(v) = &f.fixed {
            ui.weak(format!("· fixed in {v}"));
        }
    });
}

/// The last versions of an app, newest first, the first one open. Versions the user does not
/// have yet are marked, when both can be compared.
fn whats_new(ui: &mut egui::Ui, app: &App, db: &Db) {
    let installed = db.apps.get(&app.id).and_then(|rec| rec.version.as_deref());
    for (i, rel) in app.releases.iter().enumerate() {
        let mut title = format!("{} · {}", rel.label(), rel.date);
        if installed.is_some_and(|v| install::newer(&rel.version, v)) {
            title.push_str(" · not installed yet");
        }
        egui::CollapsingHeader::new(title)
            .id_salt(("release", &app.id, &rel.version))
            .default_open(i == 0)
            .show(ui, |ui| {
                for line in rel.notes.lines() {
                    match line.strip_prefix("• ") {
                        Some(item) => {
                            ui.horizontal_top(|ui| {
                                ui.weak("•");
                                ui.add(egui::Label::new(item).wrap());
                            });
                        }
                        None => {
                            ui.add_space(4.0);
                            ui.label(line);
                        }
                    }
                }
                if let Some(url) = &rel.url {
                    let text = if rel.truncated {
                        "Read the rest"
                    } else {
                        "Release page"
                    };
                    catalog_link(ui, text, url);
                }
            });
    }
}

fn icon(ui: &mut egui::Ui, app: &App, size: f32) {
    let sz = Vec2::splat(size);
    let radius = (size * 0.22) as u8;
    match &app.icon {
        Some(url) => {
            ui.add(
                egui::Image::new(url.as_str())
                    .fit_to_exact_size(sz)
                    .corner_radius(radius),
            );
        }
        None => {
            let (rect, _) = ui.allocate_exact_size(sz, Sense::hover());
            let hue = app
                .id
                .bytes()
                .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
                % 360;
            let color = egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.5, 0.7, 1.0);
            ui.painter().rect_filled(rect, radius, color);
            let letter = app
                .name
                .chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string();
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                letter,
                FontId::proportional(size * 0.5),
                Color32::WHITE,
            );
        }
    }
}

/// "Rubigo waits for the setup program of this app", and the button that ends the wait.
fn waiting_line(ui: &mut egui::Ui, name: &str, stop: &AtomicBool) {
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Waiting for the setup program of {name}."));
        stop_waiting(ui, stop);
    });
}

fn stop_waiting(ui: &mut egui::Ui, stop: &AtomicBool) {
    let button = ui.small_button("Stop waiting").on_hover_text(
        "The setup program stays open. Rubigo goes on, and does not count the app as installed \
         until Windows lists it.",
    );
    if button.clicked() {
        stop.store(true, Ordering::Relaxed);
    }
}

/// Install / Open / Remove, or the progress of a running job. `full` is for the page of the app.
fn action_buttons(
    ui: &mut egui::Ui,
    app: &App,
    db: &Db,
    jobs: &Mutex<HashMap<String, Job>>,
    action: &mut Option<(App, Op)>,
    launch: &mut Option<String>,
    full: bool,
) {
    ui.spacing_mut().item_spacing.x = 8.0;
    if let Some(job) = jobs.lock().unwrap().get(&app.id).filter(|j| j.busy()) {
        if job.waiting {
            ui.weak("Waiting…")
                .on_hover_text("It starts when the ones before it are done");
            return;
        }
        match job.progress {
            Some(p) => {
                let color = accent(ui.visuals());
                ui.add(
                    egui::ProgressBar::new(p)
                        .desired_width(if full { 200.0 } else { 120.0 })
                        .desired_height(8.0)
                        .corner_radius(4)
                        .fill(color),
                );
                ui.weak(format!("{:.0}%", p * 100.0));
            }
            None => {
                ui.spinner();
                if let Some(stop) = &job.setup {
                    ui.weak("Its setup is open…");
                    stop_waiting(ui, stop);
                    return;
                }
                ui.weak(match job.op {
                    Op::Install => "Installing…",
                    Op::Update | Op::CloseAndUpdate => "Updating…",
                    Op::Remove => "Removing…",
                });
            }
        }
        return;
    }
    if let Some(rec) = db.apps.get(&app.id) {
        let update = install::update_for(app, rec);
        if let Some(inst) = update {
            // The newer version is the thing to do here; opening the old one stays possible.
            let new = install::new_version(inst, rec);
            let text = match full {
                true => format!("Update to {}", notify::short(new)),
                false => "Update".to_owned(),
            };
            let button = accent_button(ui, &text).on_hover_text(format!(
                "{} → {}{}",
                rec.version.as_deref().unwrap_or("?"),
                new,
                match inst.kind {
                    InstallerKind::Winget { .. } => " (checked by winget, not by Rubigo)",
                    _ => "",
                }
            ));
            if button.clicked() {
                *action = Some((app.clone(), Op::Update));
            }
        }
        if !rec.run.is_empty() {
            let open = if update.is_some() {
                outline_button(ui, "Open")
            } else if full {
                accent_button(ui, "Open")
            } else {
                plain_button(ui, "Open")
            };
            if open.clicked() {
                *launch = Some(app.id.clone());
            }
        }
        if !full && rec.run.is_empty() && update.is_none() {
            ui.colored_label(ink(ui, GREEN), icon_text("\u{E73E}", "✔", "Installed"));
        }
    } else if match full {
        true => accent_button(ui, "Install"),
        // Fifty purple buttons on one page say nothing: the colour is for the page of the app.
        false => plain_button(ui, "Install"),
    }
    .clicked()
    {
        *action = Some((app.clone(), Op::Install));
    }
}

/// A link from the catalog. It is clickable only if it is a web address: the browser would
/// also open `file:` paths (network shares on Windows) and hand other schemes to other apps.
fn catalog_link(ui: &mut egui::Ui, text: &str, url: &str) {
    if link_allowed(url) {
        ui.hyperlink_to(text, url);
    } else {
        ui.label(text)
            .on_hover_text(format!("Not opened: {url:?} is not an http(s) address"));
    }
}

/// Parsed like the webbrowser crate parses it, so the scheme checked here is the one it sees.
fn link_allowed(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

#[cfg(test)]
mod tests {
    use egui::ViewportCommand;

    use super::*;

    /// Two apps at version 2.0 in the catalog. On this computer: the first at 2.0, the second at
    /// 1.0.
    fn two_apps() -> ([App; 2], Db) {
        let platform = Platform::current().unwrap();
        let app = |id: &str| -> App {
            serde_json::from_value(serde_json::json!({
                "id": id, "name": id, "summary": "", "license": "MIT", "homepage": "",
                "source_code": "", "topics": [], "installers": [{"platform": platform,
                "kind": "download", "format": "installer", "url": "https://example.org/a",
                "version": "2.0"}]
            }))
            .unwrap()
        };
        let apps = [app("a"), app("b")];
        let mut db = Db::default();
        for (app, version) in apps.iter().zip(["2.0", "1.0"]) {
            let rec = serde_json::json!({
                "method": "", "installer": app.installers[0], "version": version
            });
            db.apps
                .insert(app.id.clone(), serde_json::from_value(rec).unwrap());
        }
        (apps, db)
    }

    #[test]
    fn done_means_nothing_left_to_do() {
        let ([a, b], db) = two_apps();
        let none = Db::default();
        assert!(done(&a, Op::Install, &db) && !done(&a, Op::Install, &none));
        assert!(!done(&a, Op::Remove, &db) && done(&a, Op::Remove, &none));
        for op in [Op::Update, Op::CloseAndUpdate] {
            assert!(done(&a, op, &db) && !done(&b, op, &db));
        }
    }

    #[test]
    fn a_failure_is_forgotten_only_once_the_app_is_done() {
        let ([a, b], db) = two_apps();
        let job = |running, error: Option<&str>| {
            let mut job = Job::running(Op::Update);
            job.running = running;
            job.error = error.map(str::to_owned);
            job
        };
        let left = |make: &dyn Fn() -> Job| {
            let ids = ["a", "b", "gone"];
            let mut jobs: HashMap<_, _> = ids.map(|id| (id.to_owned(), make())).into();
            forget_done(&mut jobs, &[&a, &b], &db);
            let mut left: Vec<_> = jobs.into_keys().collect();
            left.sort();
            left
        };
        assert_eq!(left(&|| job(false, Some("why"))), ["b", "gone"]);
        // The log of what runs, or of what worked, stays.
        assert_eq!(left(&|| job(true, None)), ["a", "b", "gone"]);
        assert_eq!(left(&|| job(false, None)), ["a", "b", "gone"]);
    }

    #[test]
    fn the_queue_leaves_out_what_was_updated_since() {
        let (apps, db) = two_apps();
        let jobs = Jobs::default();
        let mut queue = Queue::new(jobs.clone());
        queue.push("a", Op::Update);
        queue.push("b", Op::Update);
        assert!(next_job(&mut queue, &apps, &db, true).is_none());
        let (next, op) = next_job(&mut queue, &apps, &db, false).unwrap();
        assert_eq!((next.id.as_str(), op), ("b", Op::Update));
        assert!(queue.is_empty() && !jobs.lock().unwrap().contains_key("a"));
    }

    #[test]
    fn a_crash_ends_its_app_and_the_next_one_starts() {
        let ([a, b], db) = two_apps();
        let apps = [a, b];
        let jobs = Jobs::default();
        let mut queue = Queue::new(jobs.clone());
        queue.push("a", Op::Install);
        queue.push("b", Op::Update);
        let desk = Desk {
            loaded: Arc::new(Mutex::new(Loaded::Loading)),
            db: Arc::default(),
            all: Arc::default(),
            jobs: jobs.clone(),
            toasts: Arc::default(),
            round: queue.round.clone(),
        };
        let (app, op) = next_job(&mut queue, &apps, &db, false).unwrap();
        (jobs.lock().unwrap()).insert(app.id.clone(), Job::running(op));
        assert!(next_job(&mut queue, &apps, &db, false).is_none());
        let job = std::thread::spawn(move || run_job(&desk, &app, op, &|| {}, |_| panic!("boom")));
        let _ = job.join();
        {
            let jobs = jobs.lock().unwrap();
            assert!(jobs["a"].failed(), "still running");
            let why = jobs["a"].error.as_deref().unwrap();
            assert!(why.contains("boom"), "{why}");
        }
        let (next, _) = next_job(&mut queue, &apps, &db, false).unwrap();
        assert_eq!(next.id, "b");
    }

    /// The user stops waiting for a setup: the app is not said to be up to date, and the queue
    /// goes on.
    #[test]
    fn a_setup_left_open_is_named_at_the_end() {
        let ([a, b], db) = two_apps();
        let apps = [a, b];
        let jobs = Jobs::default();
        let mut queue = Queue::new(jobs.clone());
        queue.push("a", Op::Install);
        queue.push("b", Op::Update);
        let desk = Desk {
            loaded: Arc::new(Mutex::new(Loaded::Loading)),
            db: Arc::default(),
            all: Arc::default(),
            jobs: jobs.clone(),
            toasts: Arc::default(),
            round: queue.round.clone(),
        };
        let (app, op) = next_job(&mut queue, &apps, &db, false).unwrap();
        (jobs.lock().unwrap()).insert(app.id.clone(), Job::running(op));
        run_job(&desk, &app, op, &|| {}, |report| {
            let stop = Arc::new(AtomicBool::new(false));
            report(Event::Waiting(stop.clone()));
            // What the button does.
            let button = jobs.lock().unwrap()["a"].setup.clone().unwrap();
            button.store(true, Ordering::Relaxed);
            assert!(stop.load(Ordering::Relaxed));
            Err(setup::Unsure("left open".into()).into())
        });
        {
            let jobs = jobs.lock().unwrap();
            assert!(jobs["a"].failed() && jobs["a"].unsure && jobs["a"].setup.is_none());
        }
        let toast = desk.toasts.lock().unwrap().pop().unwrap();
        assert!(
            !toast.ok && toast.text.contains("to check"),
            "{}",
            toast.text
        );
        let (next, _) = next_job(&mut queue, &apps, &db, false).unwrap();
        assert_eq!(next.id, "b");
        // The line comes once the other one is done too.
        assert_eq!(queue.summary(), None);
        jobs.lock().unwrap().remove("b");
        assert_eq!(queue.summary().as_deref(), Some("To check: a."));
    }

    #[test]
    fn a_plain_failure_is_not_something_to_check() {
        let ([a, _], _) = two_apps();
        let jobs = Jobs::default();
        let queue = Queue::new(jobs.clone());
        let desk = Desk {
            loaded: Arc::new(Mutex::new(Loaded::Loading)),
            db: Arc::default(),
            all: Arc::default(),
            jobs: jobs.clone(),
            toasts: Arc::default(),
            round: queue.round.clone(),
        };
        for (result, text) in [
            (Err(anyhow::anyhow!("no")), "Could not install a"),
            (Ok(()), "a is installed"),
        ] {
            (jobs.lock().unwrap()).insert("a".into(), Job::running(Op::Install));
            let failed = result.is_err();
            run_job(&desk, &a, Op::Install, &|| {}, |_| result);
            let jobs = jobs.lock().unwrap();
            assert_eq!((jobs["a"].failed(), jobs["a"].unsure), (failed, false));
            let toast = desk.toasts.lock().unwrap().pop().unwrap();
            assert_eq!((toast.text.as_str(), toast.ok), (text, !failed));
        }
        assert_eq!(queue.summary(), None);
    }

    #[test]
    fn the_app_that_runs_is_named() {
        let (apps, _) = two_apps();
        let mut catalog: Catalog =
            serde_json::from_str(r#"{"schema_version": 1, "topics": [], "apps": []}"#).unwrap();
        catalog.apps = apps.into();
        catalog.apps[1].name = "App B".into();
        let mut done = Job::running(Op::Install);
        done.running = false;
        let jobs = Mutex::new(HashMap::from([("a".to_owned(), done)]));
        assert_eq!(running_app(&catalog, &jobs), None);
        (jobs.lock().unwrap()).insert("b".into(), Job::running(Op::Install));
        assert_eq!(running_app(&catalog, &jobs).as_deref(), Some("App B"));
    }

    /// A window that is not on a screen. It reads the list of this computer and changes nothing.
    fn window() -> (LauncherApp, egui::Context) {
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        (LauncherApp::new(&cc, "no catalog".into(), false), ctx)
    }

    /// What the window asks of the system, after the user clicked on its close button or not.
    fn answer(app: &mut LauncherApp, ctx: &egui::Context, close: bool) -> Vec<ViewportCommand> {
        let root = egui::ViewportId::ROOT;
        let mut input = egui::RawInput::default();
        if close {
            let window = input.viewports.get_mut(&root).unwrap();
            window.events.push(egui::ViewportEvent::Close);
        }
        let out = ctx.run_logic(&input, |ctx| {
            eframe::App::logic(app, ctx, &mut eframe::Frame::_new_kittest());
        });
        (out.viewport_commands.get(&root).cloned()).unwrap_or_default()
    }

    #[test]
    fn the_window_does_not_close_over_an_installation() {
        let (mut app, ctx) = window();
        assert!(!answer(&mut app, &ctx, true).contains(&ViewportCommand::CancelClose));
        let jobs = app.jobs.clone();
        (jobs.lock().unwrap()).insert("a".into(), Job::running(Op::Install));
        assert!(!answer(&mut app, &ctx, false).contains(&ViewportCommand::CancelClose));
        assert!(answer(&mut app, &ctx, true).contains(&ViewportCommand::CancelClose));
        assert_eq!(app.closing, Closing::Ask);
        // The question stays until there is an answer.
        assert!(answer(&mut app, &ctx, false).is_empty());
        assert_eq!(app.closing, Closing::Ask);
        // Done before the user answered: the question goes, the window stays.
        jobs.lock().unwrap().get_mut("a").unwrap().running = false;
        assert!(answer(&mut app, &ctx, false).is_empty());
        assert_eq!(app.closing, Closing::No);
    }

    #[test]
    fn close_after_this_one_waits_for_it_and_starts_nothing_else() {
        let (mut app, ctx) = window();
        let jobs = app.jobs.clone();
        // An app that could start, if it were allowed to.
        let (apps, _) = two_apps();
        *app.loaded.lock().unwrap() = Loaded::Ready {
            catalog: Catalog {
                schema_version: 1,
                generated: None,
                topics: Vec::new(),
                apps: apps.into(),
                rubigo: None,
                signature: None,
            },
            warning: None,
        };
        app.queue.push("b", Op::Install);
        (jobs.lock().unwrap()).insert("a".into(), Job::running(Op::Install));
        app.closing = Closing::AfterThis;
        assert!(answer(&mut app, &ctx, false).is_empty());
        // A second click on the close button does not cut it short.
        assert!(answer(&mut app, &ctx, true).contains(&ViewportCommand::CancelClose));
        assert_eq!(app.closing, Closing::AfterThis);
        jobs.lock().unwrap().get_mut("a").unwrap().running = false;
        assert_eq!(answer(&mut app, &ctx, false), [ViewportCommand::Close]);
        assert!(answer(&mut app, &ctx, true).is_empty());
        assert_eq!(app.queue.len(), 1);
    }

    /// Its setup program waits for the window to close, whatever was asked since.
    #[test]
    fn rubigo_closes_for_its_own_update() {
        let (mut app, ctx) = window();
        *app.self_job.lock().unwrap() = Some(Job::running(Op::Update));
        app.queue.push("a", Op::Install);
        assert!(answer(&mut app, &ctx, true).is_empty());
    }

    #[test]
    fn a_second_rubigo_brings_the_window_back() {
        let (mut app, ctx) = window();
        for (updates, view) in [(false, View::Installed), (true, View::Updates)] {
            app.view = View::Installed;
            *app.asked.lock().unwrap() = Some(updates);
            let back = [ViewportCommand::Minimized(false), ViewportCommand::Focus];
            assert_eq!(answer(&mut app, &ctx, false), back);
            assert!(app.view == view);
            assert!(answer(&mut app, &ctx, false).is_empty());
        }
    }

    /// The question is drawn, and its keys answer it.
    #[test]
    fn escape_keeps_the_window_open() {
        let (mut app, ctx) = window();
        (app.jobs.lock().unwrap()).insert("a".into(), Job::running(Op::Install));
        let draw = |app: &mut LauncherApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.closing_question(ui.ctx()));
            // Nothing is painted here.
            out.textures_delta.clear();
        };
        for closing in [Closing::Ask, Closing::AfterThis] {
            app.closing = closing;
            draw(&mut app, Vec::new());
            assert_eq!(app.closing, closing);
            let escape = egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            draw(&mut app, vec![escape]);
            assert_eq!(app.closing, Closing::No);
        }
    }

    #[test]
    fn no_flaw_found_is_not_said_when_some_were_not_checked() {
        let line = |more: &str| {
            let app: App = serde_json::from_str(&format!(
                r#"{{"id":"a","name":"A","summary":"","license":"MIT","homepage":"","topics":[],
                "source_code":"https://github.com/a/a","installers":[],
                "certified":{{"level":"pinned","date":"2026-12-29"}}{more}}}"#
            ))
            .unwrap();
            flaws_line(&app).map(|(text, _)| text)
        };
        assert_eq!(line(""), Some("No published security flaw found"));
        assert_eq!(
            line(r#","flaws_unchecked":true"#),
            Some("Published security flaws: not all checked for this version")
        );
    }

    #[test]
    fn no_flaw_found_is_only_said_where_the_catalog_looked() {
        let line = |code: &str, certified: bool, flaws: serde_json::Value| {
            let mut app = serde_json::json!({
                "id": "a", "name": "A", "summary": "", "license": "MIT", "homepage": "",
                "topics": [], "installers": [], "source_code": code, "flaws": flaws
            });
            if certified {
                app["certified"] = serde_json::json!({"level": "pinned", "date": "2026-12-29"});
            }
            flaws_line(&serde_json::from_value(app).unwrap())
        };
        let (github, none) = ("https://github.com/a/a", serde_json::json!([]));
        assert!(line(github, true, none.clone()).is_some());
        assert_eq!(line(github, false, none.clone()), None);
        assert_eq!(line("https://gitlab.com/a/a", true, none), None);
        let flaw = serde_json::json!([{"id": "CVE-2026-1", "severity": "high",
            "date": "2026-10-27", "url": "https://github.com/a/b", "versions": ["1.0"]}]);
        assert_eq!(line(github, true, flaw), None);
    }

    #[test]
    fn flaws_title_counts_the_serious_ones_first() {
        let flaw = |severity: &str, versions: &[&str]| Flaw {
            id: "CVE-2026-1".into(),
            severity: severity.into(),
            date: "2026-10-27".into(),
            url: "https://github.com/a/b".into(),
            versions: versions.iter().map(|v| v.to_string()).collect(),
            fixed: None,
        };
        assert_eq!(
            flaws_title(&[flaw("high", &["3.6.1"]), flaw("low", &["3.6.1"])]),
            "1 serious security flaw known in version 3.6.1"
        );
        assert_eq!(
            flaws_title(&[flaw("medium", &["1.0", "1.1"]), flaw("low", &["1.1"])]),
            "2 security flaws known in version 1.0, 1.1"
        );
    }

    /// An id that is not one stops the removal before anything is deleted.
    #[test]
    fn a_removal_that_fails_is_not_announced() {
        let app: App = serde_json::from_value(serde_json::json!({
            "id": "..", "name": "A", "summary": "", "license": "MIT", "homepage": "",
            "source_code": "", "topics": [], "installers": []
        }))
        .unwrap();
        let rec: install::Installed = serde_json::from_value(serde_json::json!({
            "method": "test",
            "installer": {"platform": "linux", "kind": "download", "format": "archive"}
        }))
        .unwrap();
        assert!(try_remove(&app, &rec, &|_| {}).is_err());
        assert!(try_install(&app, &|_| {}).is_err());
        assert!(try_update(&app, None, &|_| {}).is_err());
        assert!(try_update(&app, Some(rec), &|_| {}).is_err());
    }

    #[test]
    fn link_allowed_accepts_web_addresses() {
        for url in [
            "https://example.org/#part",
            "https://github.com/SimDamDev/rubigo",
            "http://example.org/",
            "HTTPS://Example.org/x",
        ] {
            assert!(link_allowed(url), "{url}");
        }
    }

    #[test]
    fn link_allowed_refuses_everything_else() {
        for url in [
            "",
            "file:///etc/passwd",
            "file://///server/share/x.html",
            "javascript:alert(1)",
            "ms-settings:",
            "steam://run/1",
            "ftp://example.org/",
            "example.org",
            r"C:\Windows\x.html",
            r"\\server\share\x.html",
            "/etc/passwd",
        ] {
            assert!(!link_allowed(url), "{url:?} must be refused");
        }
    }
}
