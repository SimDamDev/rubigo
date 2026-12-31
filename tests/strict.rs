//! Strict mode, as the real program applies it: only downloads that the catalog pins.
#![cfg(target_os = "linux")]

mod common;

use common::{Home, ID};
use serde_json::{Value, json};

const REFUSED: &str = "strict mode: this download is not pinned";

fn latest() -> Value {
    json!({"platform": "linux", "kind": "download", "format": "appimage",
        "github": {"repo": "example/app", "asset": "AppImage$"}})
}

fn pinned() -> Value {
    json!({"platform": "linux", "kind": "download", "format": "appimage", "version": "1.0",
        "url": "https://download.example/app.AppImage", "sha256": "0".repeat(64)})
}

/// The two ways to ask for strict mode.
type Ask = (
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
);
const WAYS: [Ask; 2] = [
    (&["--strict", "install", ID], &[]),
    (&["install", ID], &[("RUBIGO_STRICT", "1")]),
];

#[test]
fn a_download_that_is_not_pinned_is_refused() {
    for (args, env) in WAYS {
        let home = Home::new();
        let out = home.run(&home.catalog(json!([latest()])), args, env);
        assert!(!out.ok && out.text.contains(REFUSED), "{}", out.text);
        assert!(home.asked().is_empty(), "asked {:?}", home.asked());
        assert!(home.installed().is_empty());
    }
}

#[test]
fn a_pinned_download_goes_on() {
    for (args, env) in WAYS {
        let home = Home::new();
        let out = home.run(&home.catalog(json!([pinned()])), args, env);
        assert!(!out.text.contains("strict mode"), "{}", out.text);
        assert_eq!(home.asked(), ["download.example:443"]);
    }
}

#[test]
fn a_package_manager_goes_on() {
    for (args, env) in WAYS {
        let home = Home::new();
        home.tool("flatpak", "exit 0");
        let flatpak = json!({"platform": "linux", "kind": "flatpak", "ref": ID});
        // Also after a download that strict mode refuses.
        let out = home.run(&home.catalog(json!([latest(), flatpak])), args, env);
        assert!(out.ok && out.text.contains(REFUSED), "{}", out.text);
        assert_eq!(home.installed(), [ID]);
    }
}

#[test]
fn it_is_off_unless_asked_for() {
    for env in [None, Some("0"), Some(""), Some("true")] {
        let home = Home::new();
        let env: Vec<_> = env.iter().map(|v| ("RUBIGO_STRICT", *v)).collect();
        let catalog = home.catalog(json!([latest()]));
        let out = home.run(&catalog, &["install", ID], &env);
        assert!(!out.text.contains("strict mode"), "{env:?}: {}", out.text);
        assert_eq!(home.asked(), ["api.github.com:443"], "{env:?}");
    }
}
