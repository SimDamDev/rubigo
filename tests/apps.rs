//! What the real program says and records after an install or a removal, good or failed.
#![cfg(target_os = "linux")]

mod common;

use common::{Home, ID};
use serde_json::{Value, json};

fn flatpak() -> Value {
    json!({"platform": "linux", "kind": "flatpak", "ref": ID})
}

fn brew(cask: bool) -> Value {
    json!({"platform": "linux", "kind": "homebrew", "package": "app", "cask": cask})
}

fn download(format: &str) -> Value {
    json!({"platform": "linux", "kind": "download", "format": format, "version": "1.0",
        "url": "https://download.example/app.AppImage", "sha256": "0".repeat(64)})
}

/// The app, in the directory where Rubigo unpacks it.
fn unpacked(home: &Home) -> std::path::PathBuf {
    let dir = home.data().join("apps").join(ID);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("app"), "old").unwrap();
    dir
}

#[test]
fn an_install_that_works_is_recorded() {
    for (installer, tool, calls) in [
        (
            flatpak(),
            "flatpak",
            vec![
                "flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo",
                "flatpak install --user -y --noninteractive flathub org.example.App",
            ],
        ),
        (brew(true), "brew", vec!["brew install --cask app"]),
        (brew(false), "brew", vec!["brew install app"]),
    ] {
        let home = Home::new();
        home.tool(tool, "printf 'one\\rtwo'");
        let out = home.run(&home.catalog(json!([installer])), &["install", ID], &[]);
        assert!(out.ok, "{}", out.text);
        assert!(out.text.contains("\none\ntwo\n"), "{}", out.text);
        assert!(out.text.contains("installed App"), "{}", out.text);
        assert_eq!(home.installed(), [ID]);
        assert_eq!(home.calls(), calls);
    }
}

#[test]
fn another_flatpak_remote_is_not_added() {
    let home = Home::new();
    home.tool("flatpak", "exit 0");
    let mut installer = flatpak();
    installer["remote"] = json!("other");
    let out = home.run(&home.catalog(json!([installer])), &["install", ID], &[]);
    assert!(out.ok, "{}", out.text);
    assert_eq!(
        home.calls(),
        ["flatpak install --user -y --noninteractive other org.example.App"]
    );
}

#[test]
fn an_install_that_fails_is_never_announced() {
    for (installer, tool) in [
        (flatpak(), "flatpak"),
        (brew(true), "brew"),
        (download("appimage"), "none"),
        (download("archive"), "none"),
        (download("installer"), "none"),
    ] {
        let home = Home::new();
        home.tool(tool, "exit 1");
        let catalog = home.catalog(json!([installer]));
        let out = home.run(&catalog, &["install", ID], &[]);
        assert!(!out.ok, "{installer}: {}", out.text);
        assert!(!out.text.contains("installed"), "{installer}: {}", out.text);
        assert!(home.installed().is_empty(), "{installer}");
        assert!(!home.data().join("apps").join(ID).exists(), "{installer}");
        // A setup program is not unpacked: it goes to the cache.
        let cached = home.path("cache/rubigo/downloads").exists();
        assert_eq!(cached, installer["format"] == "installer", "{installer}");
    }
}

#[test]
fn an_update_that_fails_keeps_the_old_version() {
    let home = Home::new();
    let dir = unpacked(&home);
    home.record(download("appimage"), &["app"], Some(dir.clone()));
    let list = home.data().join("installed.json");
    let text = std::fs::read_to_string(&list).unwrap();
    let old = text.replace("\"run\"", "\"version\":\"0.9\",\"run\"");
    std::fs::write(&list, &old).unwrap();
    let out = home.run(
        &home.catalog(json!([download("appimage")])),
        &["update"],
        &[],
    );
    assert!(!out.ok && !out.text.contains("updated"), "{}", out.text);
    assert_eq!(home.asked(), ["download.example:443"]);
    assert_eq!(std::fs::read_to_string(&list).unwrap(), old);
    assert_eq!(std::fs::read_to_string(dir.join("app")).unwrap(), "old");
}

#[test]
fn an_app_that_a_tool_removed_is_forgotten() {
    for (installer, tool, call) in [
        (
            flatpak(),
            "flatpak",
            "flatpak uninstall --user -y --noninteractive org.example.App",
        ),
        (brew(true), "brew", "brew uninstall --cask app"),
        (brew(false), "brew", "brew uninstall app"),
    ] {
        let home = Home::new();
        home.tool(tool, "exit 0");
        home.record(installer, &[], None);
        let out = home.run("unused", &["remove", ID], &[]);
        assert!(out.ok, "{}", out.text);
        assert!(home.installed().is_empty());
        assert_eq!(home.calls(), [call]);
    }
}

#[test]
fn an_app_that_a_tool_failed_to_remove_stays_listed() {
    let winget = json!({"platform": "windows", "kind": "winget", "package": "Example.App"});
    for (installer, tool) in [
        (flatpak(), "flatpak"),
        (brew(true), "brew"),
        (winget, "winget"),
    ] {
        let home = Home::new();
        home.tool(tool, "exit 1");
        home.record(installer, &[], None);
        let out = home.run("unused", &["remove", ID], &[]);
        assert!(!out.ok, "{tool}: {}", out.text);
        assert_eq!(home.installed(), [ID], "{tool}");
        assert_eq!(home.calls().len(), 1, "{tool}");
    }
}

#[test]
fn removing_an_unpacked_app_deletes_its_directory_only() {
    let home = Home::new();
    let dir = unpacked(&home);
    let other = home.data().join("apps/org.example.Other");
    std::fs::create_dir(&other).unwrap();
    home.record(download("archive"), &[], Some(dir.clone()));
    let out = home.run("unused", &["remove", ID], &[]);
    assert!(out.ok && out.text.contains("Removed"), "{}", out.text);
    assert!(!dir.exists() && other.exists());
    assert!(home.installed().is_empty());
}

#[test]
fn an_unpacked_app_that_cannot_be_deleted_stays_listed() {
    let home = Home::new();
    // A file where the directory should be: deleting the directory fails, for root too.
    let dir = home.data().join("apps").join(ID);
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(&dir, "").unwrap();
    home.record(download("archive"), &[], Some(dir.clone()));
    let out = home.run("unused", &["remove", ID], &[]);
    assert!(!out.ok && !out.text.contains("Removed"), "{}", out.text);
    assert_eq!(home.installed(), [ID]);
}

/// Of what a setup program installed, Rubigo deletes only a macOS bundle.
#[test]
fn only_a_bundle_is_deleted_after_a_setup_program() {
    for (name, deleted) in [("App.app", true), ("App", false)] {
        let home = Home::new();
        let dir = home.path(name);
        std::fs::create_dir(&dir).unwrap();
        home.record(download("installer"), &[], Some(dir.clone()));
        let out = home.run("unused", &["remove", ID], &[]);
        assert_eq!(!dir.exists(), deleted, "{name}: {}", out.text);
        assert_eq!(
            out.text.contains("Removed"),
            deleted,
            "{name}: {}",
            out.text
        );
        let told = out
            .text
            .contains("remove it with your system's uninstaller");
        assert_eq!(told, !deleted, "{name}: {}", out.text);
    }
}
