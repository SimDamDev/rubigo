//! The list of installed apps, written by one run of the real program and read by the next.
#![cfg(target_os = "linux")]

mod common;

use common::{Home, ID};
use serde_json::json;

#[test]
fn an_installed_app_can_be_opened_then_removed_by_later_runs() {
    let home = Home::new();
    home.tool("flatpak", "exit 0");
    let installer = json!({"platform": "linux", "kind": "flatpak", "ref": ID});
    let catalog = home.catalog(json!([installer]));
    assert!(home.run(&catalog, &["install", ID], &[]).ok);
    assert_eq!(home.installed(), [ID]);
    let out = home.run(&catalog, &["list"], &[]);
    assert!(out.text.starts_with(&format!("* {ID}")), "{}", out.text);

    let out = home.run(&catalog, &["run", ID], &[]);
    assert!(out.ok, "{}", out.text);
    // Rubigo does not wait for the app that it opens.
    let open = format!("flatpak run {ID}");
    let start = std::time::Instant::now();
    while home.calls().last() != Some(&open) {
        assert!(start.elapsed().as_secs() < 20, "{:?}", home.calls());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    assert!(home.run(&catalog, &["remove", ID], &[]).ok);
    assert!(home.installed().is_empty());
    let out = home.run(&catalog, &["run", ID], &[]);
    assert!(
        !out.ok && out.text.contains("not installed"),
        "{}",
        out.text
    );
}

#[test]
fn an_app_that_cannot_be_opened_is_an_error() {
    let home = Home::new();
    let installer = json!({"platform": "linux", "kind": "flatpak", "ref": ID});
    for run in [&["no-such-tool"][..], &[]] {
        home.record(installer.clone(), run, None);
        let out = home.run("unused", &["run", ID], &[]);
        assert!(!out.ok, "{run:?}: {}", out.text);
    }
}

#[test]
fn a_list_that_cannot_be_written_is_an_error() {
    let home = Home::new();
    home.tool("flatpak", "exit 0");
    // A directory where the file should go.
    std::fs::create_dir_all(home.data().join("installed.json/x")).unwrap();
    let installer = json!({"platform": "linux", "kind": "flatpak", "ref": ID});
    let catalog = home.catalog(json!([installer]));
    let out = home.run(&catalog, &["install", ID], &[]);
    assert!(!out.ok, "{}", out.text);
}
