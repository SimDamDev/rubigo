#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod catalog;
mod close;
mod found;
mod install;
mod lock;
mod notify;
mod paths;
mod queue;
mod selfupdate;
mod setup;
mod ui;

use std::time::Duration;

use anyhow::{Result, anyhow, bail};

const USAGE: &str = "\
Rubigo: install and launch open-source applications

usage: rubigo [--catalog <url|index.json|catalog-dir>] [--strict] [command]

commands:
  (none)          open the graphical launcher
  list            list apps available for this platform
                  (* installed, ^ installed with an update available)
  install <id>    install an app
  update [id]     update an app, or every app, to the version pinned in the catalog
  remove <id>     uninstall an app
  run <id>        launch an installed app
  updates         open the graphical launcher on the Updates page
  notify          tell what is new about the installed apps in a notification (Windows)

--strict only installs downloads pinned in the catalog (exact file + SHA-256), never \"latest\".

The remote catalog is accepted only with a valid minisign signature (index.json.minisig).

environment:
  RUBIGO_CATALOG            catalog source, like --catalog
  RUBIGO_STRICT=1           like --strict
  RUBIGO_CATALOG_KEY        minisign public key of a catalog you sign yourself
  RUBIGO_UNSIGNED_CATALOG=1 skip the signature check (local testing only)";

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut source =
        std::env::var("RUBIGO_CATALOG").unwrap_or_else(|_| catalog::DEFAULT_CATALOG.into());
    if let Some(pos) = args.iter().position(|a| a == "--catalog") {
        if pos + 1 >= args.len() {
            bail!("--catalog needs a value");
        }
        source = args.remove(pos + 1);
        args.remove(pos);
    }
    if let Some(pos) = args.iter().position(|a| a == "--strict") {
        args.remove(pos);
        install::set_strict(true);
    }
    match args.first().map(String::as_str) {
        None => gui(source, false),
        Some("updates") => gui(source, true),
        Some("notify") => notify::run(&source),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(cmd) => cli(&source, cmd, args.get(1).map(String::as_str)),
    }
}

fn gui(source: String, updates: bool) -> Result<()> {
    // Held until the window closes.
    let window = match lock::window() {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            eprintln!("Rubigo is already open");
            return lock::show_window(updates);
        }
        // A disk that knows no locks: a second window is better than none.
        Err(e) => {
            eprintln!("warning: {e:#}");
            None
        }
    };
    let alone = window.is_some();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Rubigo")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([720.0, 420.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
                    .expect("bundled icon is a valid PNG"),
            ),
        // OpenGL works on the widest range of (older) machines; RUBIGO_RENDERER=wgpu opts out.
        renderer: match std::env::var("RUBIGO_RENDERER").as_deref() {
            Ok("wgpu") => eframe::Renderer::Wgpu,
            _ => eframe::Renderer::Glow,
        },
        ..Default::default()
    };
    eframe::run_native(
        "ch.simdam.launcher",
        options,
        Box::new(move |cc| {
            let app = ui::LauncherApp::new(cc, source, updates);
            if alone {
                app.listen(&cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

fn cli(source: &str, cmd: &str, id: Option<&str>) -> Result<()> {
    let report = |ev: install::Event| {
        if let install::Event::Log(line) = ev {
            eprintln!("{line}");
        }
    };
    // The window or another command may be installing: then refuse, and do not start a second one.
    let _lock = match cmd {
        "install" | "update" | "remove" => Some(lock::installing(1, Duration::ZERO, &report)?),
        _ => None,
    };
    let mut db = install::Db::load();
    if cmd == "run" || cmd == "remove" {
        let id = id.ok_or_else(|| anyhow!("{cmd} needs an app id"))?;
        let rec = db
            .apps
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("{id} is not installed"))?;
        if cmd == "run" {
            return install::launch(&rec);
        }
        install::uninstall(id, &rec, &report)?;
        return db.change(|apps| {
            apps.remove(id);
        });
    }

    let (cat, warning) = catalog::load(source)?;
    if let Some(w) = warning {
        eprintln!("warning: using cached catalog: {w}");
    }
    match cmd {
        "list" => {
            install::refresh_offers();
            let db = found::merge(&db, &cat.apps);
            for app in &cat.apps {
                let via = install::candidates(app).first().map(|i| i.kind.label());
                let state = match db.apps.get(&app.id) {
                    Some(rec) if install::update_for(app, rec).is_some() => "^",
                    Some(_) => "*",
                    None => " ",
                };
                println!(
                    "{state} {:32} {:14} {:18} {}",
                    app.id,
                    app.name,
                    app.license,
                    via.unwrap_or_else(|| "(not available here)".into())
                );
            }
            Ok(())
        }
        "install" => {
            let id = id.ok_or_else(|| anyhow!("install needs an app id"))?;
            let app = cat
                .apps
                .iter()
                .find(|a| a.id == id)
                .ok_or_else(|| anyhow!("{id} is not in the catalog"))?;
            for p in app.problems_here() {
                eprintln!("known problem on this computer: {} {}", p.text, p.url);
            }
            let rec = install::first_that_works(&install::candidates(app), &report, |inst| {
                install::install(app, inst, db.apps.get(id), &report)
            })?;
            println!("installed {} ({})", app.name, rec.run.join(" "));
            db.change(|apps| {
                apps.insert(app.id.clone(), rec);
            })
        }
        "update" => {
            if let Some(id) = id {
                if !db.apps.contains_key(id) {
                    bail!("{id} is not installed");
                }
                if !cat.apps.iter().any(|a| a.id == id) {
                    bail!("{id} is not in the catalog");
                }
            }
            let (mut done, mut failed) = (0, 0);
            install::refresh_offers();
            let mut known = db.clone();
            install::add_offers(&mut known);
            for app in cat.apps.iter().filter(|a| id.is_none_or(|id| a.id == id)) {
                let Some(rec) = known.apps.get(&app.id) else {
                    continue;
                };
                let Some(inst) = install::update_for(app, rec) else {
                    continue;
                };
                match install::install(app, inst, Some(rec), &report) {
                    Ok(new) => {
                        println!(
                            "updated {} to {}",
                            app.name,
                            install::new_version(inst, rec)
                        );
                        db.change(|apps| {
                            apps.insert(app.id.clone(), new);
                        })?;
                        done += 1;
                    }
                    Err(e) => {
                        eprintln!("failed: {}: {e:#}", app.name);
                        failed += 1;
                    }
                }
            }
            if failed > 0 {
                bail!("updates failed: {failed}");
            }
            if done == 0 {
                println!("nothing to update");
            }
            Ok(())
        }
        other => bail!("unknown command {other}\n\n{USAGE}"),
    }
}
