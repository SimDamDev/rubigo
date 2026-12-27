//! egui front end.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke,
    StrokeKind, TextStyle, UiBuilder, Vec2, pos2, vec2,
};

use crate::catalog::{
    App, Catalog, Flaw, InstallerKind, LauncherFile, LauncherRelease, Maturity, Platform,
    SignatureStatus,
};
use crate::found;
use crate::install::{self, Db, Event};
use crate::selfupdate;

const ACCENT: Color32 = Color32::from_rgb(124, 92, 255);
const GREEN: Color32 = Color32::from_rgb(46, 170, 104);
const RED: Color32 = Color32::from_rgb(220, 72, 72);
const AMBER: Color32 = Color32::from_rgb(222, 150, 40);
const CARD_MIN_WIDTH: f32 = 290.0;
const CARD_HEIGHT: f32 = 156.0;
const GAP: f32 = 14.0;

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Install,
    Update,
    Remove,
}

struct Job {
    op: Op,
    running: bool,
    progress: Option<f32>,
    log: Vec<String>,
    error: Option<String>,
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
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    toasts: Arc<Mutex<Vec<Toast>>>,
    view: View,
    query: String,
    selected: Option<String>,
    /// What "Update all" still has to do. One at a time: Windows refuses two setups at once.
    queue: VecDeque<String>,
    /// The maturities the user chose to hide.
    hidden: HashSet<String>,
    /// The update of Rubigo itself, once started.
    self_job: Arc<Mutex<Option<Job>>>,
}

impl LauncherApp {
    pub fn new(cc: &eframe::CreationContext<'_>, source: String) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let app = Self {
            source,
            loaded: Arc::new(Mutex::new(Loaded::Loading)),
            db: Arc::new(Mutex::new(Db::load())),
            all: Arc::new(Mutex::new(Db::load())),
            checked: Arc::new(Mutex::new((Instant::now(), false))),
            announced: Arc::default(),
            focused: true,
            jobs: Arc::default(),
            toasts: Arc::default(),
            view: View::Discover,
            query: String::new(),
            selected: None,
            queue: VecDeque::new(),
            hidden: HashSet::new(),
            self_job: Arc::default(),
        };
        app.reload(&cc.egui_ctx);
        app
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
                    let merged = found::merge(&db.lock().unwrap().clone(), &catalog.apps);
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
                    *loaded.lock().unwrap() = Loaded::Ready { catalog, warning };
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

    fn start(&self, ctx: &egui::Context, app: &App, op: Op) {
        let (loaded, all) = (self.loaded.clone(), self.all.clone());
        let (jobs, db, toasts, ctx, app) = (
            self.jobs.clone(),
            self.db.clone(),
            self.toasts.clone(),
            ctx.clone(),
            app.clone(),
        );
        jobs.lock().unwrap().insert(
            app.id.clone(),
            Job {
                op,
                running: true,
                progress: None,
                log: Vec::new(),
                error: None,
            },
        );
        std::thread::spawn(move || {
            let report = |ev: Event| {
                if let Some(job) = jobs.lock().unwrap().get_mut(&app.id) {
                    match ev {
                        Event::Log(line) => job.log.push(line),
                        Event::Progress(p) => job.progress = p,
                    }
                }
                ctx.request_repaint();
            };
            let result = match op {
                Op::Install => try_install(&app, &report).map(|rec| {
                    db.lock().unwrap().apps.insert(app.id.clone(), rec);
                }),
                Op::Update => {
                    let rec = all.lock().unwrap().apps.get(&app.id).cloned();
                    try_update(&app, rec, &report).map(|rec| {
                        db.lock().unwrap().apps.insert(app.id.clone(), rec);
                    })
                }
                Op::Remove => {
                    let rec = all.lock().unwrap().apps.get(&app.id).cloned();
                    match rec {
                        Some(rec) => try_remove(&app, &rec, &report).map(|()| {
                            db.lock().unwrap().apps.remove(&app.id);
                        }),
                        None => Ok(()),
                    }
                }
            };
            let result = result.and_then(|()| db.lock().unwrap().save());
            rescan(&loaded, &db, &all);
            let (text, ok) = match (&result, op) {
                (Ok(()), Op::Install) => (format!("{} is installed", app.name), true),
                (Ok(()), Op::Update) => (format!("{} is up to date", app.name), true),
                (Ok(()), Op::Remove) => (format!("{} was removed", app.name), true),
                (Err(_), Op::Install) => (format!("Could not install {}", app.name), false),
                (Err(_), Op::Update) => (format!("Could not update {}", app.name), false),
                (Err(_), Op::Remove) => (format!("Could not remove {}", app.name), false),
            };
            toasts.lock().unwrap().push(Toast::new(text, ok));
            if let Some(job) = jobs.lock().unwrap().get_mut(&app.id) {
                job.running = false;
                job.progress = None;
                if let Err(e) = result {
                    job.log.push(format!("Error: {e:#}"));
                    job.error = Some(format!("{e:#}"));
                }
            }
            ctx.request_repaint();
        });
    }

    /// Download the setup program of a later Rubigo, start it and close.
    fn update_self(&self, ctx: &egui::Context, version: String, file: LauncherFile) {
        let (job, ctx) = (self.self_job.clone(), ctx.clone());
        *job.lock().unwrap() = Some(Job {
            op: Op::Update,
            running: true,
            progress: None,
            log: Vec::new(),
            error: None,
        });
        std::thread::spawn(move || {
            let report = |ev: Event| {
                if let (Event::Progress(p), Some(job)) = (ev, job.lock().unwrap().as_mut()) {
                    job.progress = p;
                }
                ctx.request_repaint();
            };
            let result = selfupdate::fetch(&file, &version, &report)
                .and_then(|setup| selfupdate::run_setup(&setup));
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

    fn toast(&self, text: String, ok: bool) {
        self.toasts.lock().unwrap().push(Toast::new(text, ok));
    }
}

/// Try the usable installers in preference order until one succeeds.
fn try_install(app: &App, report: install::Report) -> anyhow::Result<install::Installed> {
    let candidates = install::candidates(app);
    let mut last_err = anyhow::anyhow!("no installer for this platform");
    for inst in candidates {
        match install::install(app, inst, None, report) {
            Ok(rec) => return Ok(rec),
            Err(e) => {
                report(Event::Log(format!("Failed: {e:#}")));
                last_err = e;
            }
        }
    }
    Err(last_err)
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

fn setup_style(ctx: &egui::Context) {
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
        let radius = CornerRadius::same(8);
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
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.hyperlink_color = if v.dark_mode {
            Color32::from_rgb(165, 145, 255)
        } else {
            Color32::from_rgb(98, 66, 230)
        };
        if v.dark_mode {
            v.panel_fill = Color32::from_rgb(24, 24, 30);
            v.window_fill = Color32::from_rgb(34, 34, 42);
            v.faint_bg_color = Color32::from_rgb(34, 34, 43);
            v.extreme_bg_color = Color32::from_rgb(17, 17, 22);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(46, 46, 58);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(56, 56, 70);
        } else {
            v.panel_fill = Color32::from_rgb(246, 246, 250);
            v.window_fill = Color32::WHITE;
            v.faint_bg_color = Color32::WHITE;
            v.extreme_bg_color = Color32::from_rgb(236, 236, 243);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(232, 232, 240);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(222, 222, 234);
        }
    });
}

/// Background of the sidebar and details pane: a shade apart from the main area.
fn side_fill(v: &egui::Visuals) -> Color32 {
    if v.dark_mode {
        Color32::from_rgb(19, 19, 24)
    } else {
        Color32::from_rgb(237, 237, 244)
    }
}

fn card_stroke(v: &egui::Visuals) -> Color32 {
    if v.dark_mode {
        Color32::from_rgb(48, 48, 60)
    } else {
        Color32::from_rgb(222, 222, 232)
    }
}

/// A stable colour per topic, for the sidebar dots.
fn topic_color(id: &str) -> Color32 {
    let hue = id
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
        % 360;
    egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.55, 0.85, 1.0).into()
}

impl eframe::App for LauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut want_reload = false;
        let mut want_check = false;

        // Keyboard: Ctrl+F or / focuses search, Esc clears search, then closes the details pane.
        let search_id = egui::Id::unique("search");
        let search_focused = ctx.memory(|m| m.has_focus(search_id));
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                || (!search_focused && i.consume_key(egui::Modifiers::NONE, egui::Key::Slash))
            {
                ctx.memory_mut(|m| m.request_focus(search_id));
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

        egui::Panel::top("top")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(side_fill(ui.visuals()))
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new(egui::include_image!("../assets/icon-128.png"))
                            .fit_to_exact_size(Vec2::splat(30.0)),
                    );
                    ui.label(RichText::new("Rubigo").size(18.0).strong());
                    ui.add_space(24.0);
                    let search = egui::TextEdit::singleline(&mut self.query)
                        .id(search_id)
                        .hint_text("Search apps…   Ctrl+F")
                        .margin(vec2(12.0, 7.0))
                        .desired_width((ui.available_width() - 560.0).clamp(120.0, 460.0));
                    let resp = ui.add(search);
                    if resp.changed() && !self.query.is_empty() {
                        self.selected = None;
                    }
                    if !self.query.is_empty()
                        && ui.small_button("✕").on_hover_text("Clear").clicked()
                    {
                        self.query.clear();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.menu_button(
                            concat!("Rubigo ", env!("CARGO_PKG_VERSION"), "  ▼"),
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
                        if self.checked.lock().unwrap().1 {
                            ui.spinner();
                        } else if ui
                            .button("⟳ Check for updates")
                            .on_hover_text("Rubigo also checks by itself every half hour")
                            .clicked()
                        {
                            want_check = true;
                        }
                        let host = Platform::current()
                            .map(Platform::label)
                            .unwrap_or("unsupported OS");
                        ui.weak(format!("{host} · {}", std::env::consts::ARCH));
                        if let Loaded::Ready { catalog, .. } = &*loaded {
                            match catalog.signature {
                                Some(SignatureStatus::Verified) => {
                                    ui.weak("· ✔ signed catalog").on_hover_text(
                                        "index.json carries a valid Rubigo signature",
                                    );
                                }
                                Some(SignatureStatus::Skipped) => {
                                    ui.colored_label(RED, "· unsigned catalog").on_hover_text(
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
        let warning = match &*loaded {
            Loaded::Ready { warning, .. } => warning.clone(),
            _ => None,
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
        let installed_count = shown.iter().filter(|a| db.apps.contains_key(&a.id)).count();
        let update_count = shown.iter().filter(|a| has_update(a, &db)).count();

        let mut go: Option<View> = None;
        let mut self_update: Option<(String, LauncherFile)> = None;
        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(214.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(side_fill(ui.visuals()))
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(rel) = selfupdate::available(catalog) {
                        self_update = rubigo_update(ui, rel, &self.self_job, &self.jobs);
                    }
                    section_label(ui, "LIBRARY");
                    if nav_item(
                        ui,
                        self.view == View::Discover,
                        ACCENT,
                        "Discover",
                        Some(shown.len()),
                    ) {
                        go = Some(View::Discover);
                    }
                    if nav_item(
                        ui,
                        self.view == View::Installed,
                        GREEN,
                        "Installed",
                        Some(installed_count),
                    ) {
                        go = Some(View::Installed);
                    }
                    // Kept while it is open, or the last update would pull the page away.
                    if (update_count > 0 || self.view == View::Updates)
                        && nav_item(
                            ui,
                            self.view == View::Updates,
                            AMBER,
                            "Updates",
                            Some(update_count),
                        )
                    {
                        go = Some(View::Updates);
                    }
                    ui.add_space(10.0);
                    section_label(ui, "CATEGORIES");
                    for t in &catalog.topics {
                        let n = shown.iter().filter(|a| a.topics.contains(&t.id)).count();
                        if n == 0 {
                            continue;
                        }
                        let sel = self.view == View::Topic(t.id.clone());
                        if nav_item(ui, sel, topic_color(&t.id), &t.name, Some(n)) {
                            go = Some(View::Topic(t.id.clone()));
                        }
                    }
                    ui.add_space(14.0);
                    let mut tools: Vec<_> = unlock.iter().collect();
                    tools.sort();
                    for (tool, n) in tools {
                        hint_box(
                            ui,
                            &format!("Install {} to get {n} more apps.", tool_name(tool)),
                        );
                    }
                    if let Some(w) = &warning {
                        hint_box(ui, "Offline: showing the cached catalog.").on_hover_text(w);
                    }
                });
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

        let selected = self
            .selected
            .as_ref()
            .and_then(|id| shown.iter().copied().find(|a| &a.id == id));
        let mut action: Option<(App, Op)> = None;
        let mut launch: Option<String> = None;
        let mut close_details = false;

        if let Some(app) = selected {
            egui::Panel::right("details")
                .resizable(true)
                .default_size(380.0)
                .min_size(300.0)
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(side_fill(ui.visuals()))
                        .inner_margin(egui::Margin::same(18)),
                )
                .show(ui, |ui| {
                    // Outside the scroll area: always in sight, and clear of the scroll bar.
                    ui.with_layout(Layout::top_down(Align::Max), |ui| {
                        close_details = ui
                            .button("✕  Close")
                            .on_hover_text("Back to the list (Esc)")
                            .clicked();
                    });
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        details(ui, app, catalog, &db, &self.jobs, &mut action, &mut launch);
                    });
                });
        }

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
                                "{} open-source apps ready to install on {}",
                                shown.len(),
                                Platform::current()
                                    .map(Platform::label)
                                    .unwrap_or("this system"),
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

                ui.label(RichText::new(title).size(26.0).strong());
                if !subtitle.is_empty() {
                    ui.weak(subtitle);
                }
                if !searching && self.view == View::Updates {
                    if self.queue.is_empty() && !apps.is_empty() {
                        ui.add_space(6.0);
                        if accent_button(ui, "Update all").clicked() {
                            self.queue = apps.iter().map(|a| a.id.clone()).collect();
                        }
                    } else if !self.queue.is_empty() {
                        ui.add_space(6.0);
                        if ui
                            .button("Stop after this one")
                            .on_hover_text(format!("{} still waiting", self.queue.len()))
                            .clicked()
                        {
                            self.queue.clear();
                        }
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
                        } else if self.view == View::Updates {
                            ui.label(RichText::new("✔ Everything is up to date").size(17.0));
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
                        for row in apps.chunks(cols) {
                            ui.horizontal(|ui| {
                                for app in row {
                                    let is_sel = self.selected.as_deref() == Some(app.id.as_str());
                                    if card(
                                        ui,
                                        app,
                                        catalog,
                                        vec2(card_w, CARD_HEIGHT),
                                        is_sel,
                                        &db,
                                        &self.jobs,
                                        &mut action,
                                        &mut launch,
                                    ) {
                                        // A second click on the open app closes its page.
                                        self.selected = (!is_sel).then(|| app.id.clone());
                                    }
                                }
                            });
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

        self.queue
            .retain(|id| shown.iter().any(|a| &a.id == id && has_update(a, &db)));
        let next_update = self
            .queue
            .front()
            .and_then(|id| shown.iter().find(|a| &a.id == id))
            .map(|a| (*a).clone());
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
        if close_details {
            self.selected = None;
        }
        // "Update all": the next one starts when nothing else runs.
        if action.is_none()
            && !self.jobs.lock().unwrap().values().any(|j| j.running)
            && let Some(app) = next_update
        {
            self.queue.pop_front();
            self.start(&ctx, &app, Op::Update);
        }
        if let Some((app, op)) = action {
            self.selected = Some(app.id.clone());
            self.start(&ctx, &app, op);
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

fn tool_name(tool: &str) -> &str {
    match tool {
        "flatpak" => "Flatpak",
        "winget" => "winget",
        "brew" => "Homebrew",
        t => t,
    }
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(text)
            .size(10.5)
            .strong()
            .color(ui.visuals().weak_text_color()),
    );
    ui.add_space(2.0);
}

/// A full-width sidebar entry: icon, label and a count on the right.
fn nav_item(
    ui: &mut egui::Ui,
    selected: bool,
    dot: Color32,
    label: &str,
    count: Option<usize>,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let v = ui.visuals();
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 8, ACCENT);
    } else if resp.hovered() {
        painter.rect_filled(rect, 8, v.widgets.hovered.weak_bg_fill);
    }
    let fg = if selected {
        Color32::WHITE
    } else {
        v.text_color()
    };
    painter.circle_filled(
        rect.left_center() + vec2(18.0, 0.0),
        4.5,
        if selected { Color32::WHITE } else { dot },
    );
    painter.text(
        rect.left_center() + vec2(34.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        fg,
    );
    if let Some(n) = count {
        painter.text(
            rect.right_center() - vec2(12.0, 0.0),
            Align2::RIGHT_CENTER,
            n.to_string(),
            FontId::proportional(12.0),
            if selected {
                Color32::from_white_alpha(200)
            } else {
                v.weak_text_color()
            },
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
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
    egui::Frame::new()
        .fill(ACCENT.gamma_multiply(0.16))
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
            let busy = jobs.lock().unwrap().values().any(|j| j.running);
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
    ui.add(
        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong())
            .fill(ACCENT)
            .corner_radius(14)
            .min_size(vec2(84.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn outline_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(ACCENT).strong())
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, ACCENT))
            .corner_radius(14)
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
                (color, color.gamma_multiply(0.16), color)
            } else {
                (weak, Color32::TRANSPARENT, weak.gamma_multiply(0.5))
            };
            let mark = if on { "✔ " } else { "" };
            let resp = ui
                .add(
                    egui::Button::new(RichText::new(format!("{mark}{label}  {n}")).color(text))
                        .fill(fill)
                        .stroke(Stroke::new(1.0, line))
                        .corner_radius(14)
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
    egui::Frame::new()
        .fill(color.gamma_multiply(0.16))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).color(color));
        })
        .response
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
            .map(install::pinned_version)
            .find(|v| !v.is_empty())
    };
    let version = installed
        .or_else(pinned)
        .or_else(|| app.releases.first().map(|r| r.version.as_str()))?;
    // "artcraft-v0.41.1" -> "0.41.1"
    let start = version.find(|c: char| c.is_ascii_digit())?;
    Some(&version[start..])
}

/// One app tile in the grid. Returns true when the tile itself (not a button) was clicked.
#[allow(clippy::too_many_arguments)]
fn card(
    ui: &mut egui::Ui,
    app: &App,
    catalog: &Catalog,
    size: Vec2,
    is_sel: bool,
    db: &Db,
    jobs: &Mutex<HashMap<String, Job>>,
    action: &mut Option<(App, Op)>,
    launch: &mut Option<String>,
) -> bool {
    // Allocate (and sense) the tile before adding its widgets, so the buttons inside stay on
    // top and keep their own clicks.
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let v = ui.visuals().clone();
    let hovered = ui.rect_contains_pointer(rect);
    let stroke = if is_sel {
        Stroke::new(2.0, ACCENT)
    } else if hovered {
        Stroke::new(1.0, ACCENT.gamma_multiply(0.7))
    } else {
        Stroke::new(1.0, card_stroke(&v))
    };
    let fill = if hovered && !is_sel {
        v.faint_bg_color.lerp_to_gamma(ACCENT, 0.04)
    } else {
        v.faint_bg_color
    };
    ui.painter()
        .rect(rect, 14, fill, stroke, StrokeKind::Inside);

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
                        if let Some(version) = card_version(app, db) {
                            ui.weak(RichText::new(version).small());
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&app.name).size(16.0).strong())
                                    .truncate(),
                            );
                        });
                    });
                });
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
        if app.flaws.iter().any(Flaw::serious) {
            chip(ui, "⚠ Security flaw", RED);
        } else if maturity_chip(ui, app.maturity.as_ref(), false) {
            // Said it all: no room for more next to Open and Update.
        } else if let Some(t) = app.topics.first()
                // Open and Update need the room of a long topic name.
                && !has_update(app, db)
        {
            chip(ui, topic_name(catalog, t), v.weak_text_color());
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            action_buttons(ui, app, db, jobs, action, launch, false);
        });
    }

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[allow(clippy::too_many_arguments)]
fn details(
    ui: &mut egui::Ui,
    app: &App,
    catalog: &Catalog,
    db: &Db,
    jobs: &Mutex<HashMap<String, Job>>,
    action: &mut Option<(App, Op)>,
    launch: &mut Option<String>,
) {
    ui.horizontal(|ui| {
        icon(ui, app, 84.0);
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.add_space(8.0);
            ui.label(RichText::new(&app.name).size(24.0).strong());
            if !app.developer.is_empty() {
                ui.weak(&app.developer);
            }
            if db.apps.contains_key(&app.id) {
                ui.colored_label(GREEN, "✔ Installed");
            }
        });
    });
    ui.add_space(12.0);
    ui.horizontal(|ui| action_buttons(ui, app, db, jobs, action, launch, true));
    if let Some(job) = jobs.lock().unwrap().get(&app.id)
        && let Some(err) = &job.error
        && !job.running
    {
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(RED.gamma_multiply(0.14))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(RED, err);
            });
    }
    if !app.flaws.is_empty() {
        ui.add_space(12.0);
        known_flaws(ui, app);
    }
    ui.add_space(14.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        maturity_chip(ui, app.maturity.as_ref(), true);
        for t in &app.topics {
            chip(ui, topic_name(catalog, t), ACCENT);
        }
        chip(ui, &app.license, ui.visuals().weak_text_color());
    });
    ui.add_space(12.0);
    ui.label(RichText::new(&app.summary).size(15.0).strong());
    for para in app
        .description
        .split("\n\n")
        .filter(|p| !p.trim().is_empty())
    {
        ui.add_space(4.0);
        ui.label(para.trim());
    }

    if !app.releases.is_empty() {
        ui.add_space(14.0);
        whats_new(ui, app, db);
    }

    ui.add_space(14.0);
    section_label(ui, "LINKS");
    catalog_link(ui, "Website", &app.homepage);
    catalog_link(ui, "Source code", &app.source_code);

    ui.add_space(10.0);
    section_label(ui, "INFORMATION");
    egui::Grid::new("meta")
        .num_columns(2)
        .spacing([14.0, 6.0])
        .show(ui, |ui| {
            ui.weak("License");
            ui.label(&app.license);
            ui.end_row();
            ui.weak("Platforms");
            ui.label(
                app.platforms()
                    .iter()
                    .map(|p| p.label())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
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
                    ui.colored_label(ACCENT, install::pinned_version(inst));
                    ui.end_row();
                }
            } else if let Some(inst) = install::candidates(app).first() {
                ui.weak("Installs via");
                ui.label(inst.kind.label());
                ui.end_row();
            }
        });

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
    section_label(ui, "WHAT'S NEW");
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

/// Install / Open / Remove, or the progress of a running job. `full` adds Remove (details pane).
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
    if let Some(job) = jobs.lock().unwrap().get(&app.id).filter(|j| j.running) {
        match job.progress {
            Some(p) => {
                ui.add(
                    egui::ProgressBar::new(p)
                        .desired_width(if full { 200.0 } else { 120.0 })
                        .desired_height(8.0)
                        .corner_radius(4)
                        .fill(ACCENT),
                );
                ui.weak(format!("{:.0}%", p * 100.0));
            }
            None => {
                ui.spinner();
                ui.weak(match job.op {
                    Op::Install => "Installing…",
                    Op::Update => "Updating…",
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
            let button = accent_button(ui, "Update").on_hover_text(format!(
                "{} → {}",
                rec.version.as_deref().unwrap_or("?"),
                install::pinned_version(inst)
            ));
            if button.clicked() {
                *action = Some((app.clone(), Op::Update));
            }
        }
        if !rec.run.is_empty() {
            let open = if update.is_some() {
                outline_button(ui, "Open")
            } else {
                accent_button(ui, "Open")
            };
            if open.clicked() {
                *launch = Some(app.id.clone());
            }
        }
        if full {
            let remove = ui
                .add(
                    egui::Button::new(RichText::new("Remove").color(RED))
                        .corner_radius(14)
                        .stroke(Stroke::new(1.0, RED.gamma_multiply(0.6)))
                        .fill(Color32::TRANSPARENT)
                        .min_size(vec2(72.0, 28.0)),
                )
                .on_hover_text("Uninstall this app");
            if remove.clicked() {
                *action = Some((app.clone(), Op::Remove));
            }
        } else if rec.run.is_empty() && update.is_none() {
            ui.colored_label(GREEN, "✔ Installed");
        }
    } else if accent_button(ui, "Install").clicked() {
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
    use super::*;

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
