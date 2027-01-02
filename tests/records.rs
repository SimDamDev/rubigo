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

/// Another Rubigo, of a version that does not wait for this one, writes the list meanwhile.
#[test]
fn what_another_rubigo_recorded_meanwhile_is_kept() {
    const OTHER: &str = "org.example.Other";
    let home = Home::new();
    let installer = json!({"platform": "linux", "kind": "flatpak", "ref": ID});
    std::fs::create_dir_all(home.data()).unwrap();
    let list = json!({"apps": {OTHER: {"method": "test", "installer": installer}}});
    let file = home.data().join("installed.json");
    home.tool(
        "flatpak",
        &format!("printf %s '{list}' > '{}'", file.display()),
    );
    let out = home.run(&home.catalog(json!([installer])), &["install", ID], &[]);
    assert!(out.ok, "{}", out.text);
    assert_eq!(home.installed(), [ID, OTHER]);
}

#[test]
fn two_rubigo_never_install_at_the_same_time() {
    let home = Home::new();
    // It installs until the test lets it end, and for 20 seconds at most.
    let (started, go) = (home.path("started"), home.path("go"));
    home.tool(
        "flatpak",
        &format!(
            "[ \"$1\" = install ] || exit 0\n: > '{}'\nn=0\n\
             while [ ! -e '{}' ] && [ $n -lt 200 ]; do /bin/sleep 0.1; n=$((n+1)); done",
            started.display(),
            go.display()
        ),
    );
    let installer = json!({"platform": "linux", "kind": "flatpak", "ref": ID});
    let catalog = home.catalog(json!([installer]));
    let second = std::thread::scope(|s| {
        let first = s.spawn(|| home.run(&catalog, &["install", ID], &[]));
        let start = std::time::Instant::now();
        while !started.exists() {
            assert!(start.elapsed().as_secs() < 15, "the first did not start");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let second = ["install", "update", "remove"].map(|cmd| {
            let out = home.run(&catalog, &[cmd, ID], &[]);
            (cmd, out.ok, out.text)
        });
        // Reading the list stays possible.
        assert!(home.run(&catalog, &["list"], &[]).ok);
        std::fs::write(&go, "").unwrap();
        let first = first.join().unwrap();
        assert!(first.ok, "{}", first.text);
        second
    });
    for (cmd, ok, text) in second {
        assert!(!ok && text.contains("another Rubigo"), "{cmd}: {text}");
    }
    assert_eq!(home.installed(), [ID]);
    assert_eq!(home.calls().len(), 2, "{:?}", home.calls());
}

/// The test holds the lock, as the Rubigo that has a window does.
#[test]
fn a_second_window_calls_the_first_one() {
    let home = Home::new();
    std::fs::create_dir_all(home.data()).unwrap();
    let ask = home.data().join("window.ask");
    let first = std::fs::File::create(home.data().join("window.lock")).unwrap();
    first.try_lock().unwrap();
    for (args, page) in [(&[][..], ""), (&["updates"], "updates")] {
        let out = home.run("unused", args, &[]);
        assert!(out.ok && out.text.contains("already open"), "{}", out.text);
        assert_eq!(std::fs::read_to_string(&ask).unwrap(), page);
        std::fs::remove_file(&ask).unwrap();
    }
    // Once it is closed, the next one opens its own window. There is no screen here.
    drop(first);
    let out = home.run("unused", &[], &[]);
    assert!(
        !out.ok && !out.text.contains("already open"),
        "{}",
        out.text
    );
    assert!(!ask.exists());
}
