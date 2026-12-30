//! The signature of a catalog read over the network, as the real program checks it.
#![cfg(target_os = "linux")]

mod common;

use common::{Home, Out, response, serve};

const INDEX: &str = include_str!("fixtures/index.json");
const SIG: &str = include_str!("fixtures/index.json.minisig");
const KEY_A: &str = include_str!("fixtures/test-key-a.pub");
const KEY_B: &str = include_str!("fixtures/test-key-b.pub");

/// A server with this index, and this signature next to it.
fn server(index: &'static str, sig: Option<&'static str>) -> String {
    let base = serve(move |line| match line.split_whitespace().nth(1) {
        Some("/index.json") => response("200 OK", index.as_bytes()),
        Some("/index.json.minisig") if sig.is_some() => response("200 OK", sig.unwrap().as_bytes()),
        _ => response("404 Not Found", b""),
    });
    format!("{base}/index.json")
}

/// `rubigo list` with the public key in `key`, a minisign file.
fn list(home: &Home, url: &str, key: &str, env: &[(&str, &str)]) -> Out {
    let key = key.lines().nth(1).unwrap();
    home.run(
        url,
        &["list"],
        &[&[("RUBIGO_CATALOG_KEY", key)], env].concat(),
    )
}

const GONE: &str = "http://127.0.0.1:1/index.json";

#[test]
fn a_signed_catalog_is_accepted_and_kept_for_later() {
    let home = Home::new();
    let out = list(&home, &server(INDEX, Some(SIG)), KEY_A, &[]);
    assert!(out.ok && !out.text.contains("warning"), "{}", out.text);
    // Offline, the kept copy serves, and its signature is checked again.
    let out = list(&home, GONE, KEY_A, &[]);
    assert!(
        out.ok && out.text.contains("cached catalog"),
        "{}",
        out.text
    );
    // So it does when the signature cannot be read.
    let out = list(&home, &server(INDEX, None), KEY_A, &[]);
    assert!(
        out.ok && out.text.contains("cached catalog"),
        "{}",
        out.text
    );
    let out = list(&home, GONE, KEY_B, &[]);
    assert!(!out.ok, "{}", out.text);
}

#[test]
fn a_catalog_that_does_not_verify_is_refused() {
    let changed: &'static str = INDEX.replace("[]", "[ ]").leak();
    for (what, index, sig, key) in [
        ("another key", INDEX, Some(SIG), KEY_B),
        ("a changed index", changed, Some(SIG), KEY_A),
        ("a signature that is not one", INDEX, Some("x"), KEY_A),
        ("no signature", INDEX, None, KEY_A),
    ] {
        let home = Home::new();
        let out = list(&home, &server(index, sig), key, &[]);
        assert!(
            !out.ok && out.text.contains("signature"),
            "{what}: {}",
            out.text
        );
        assert!(!home.path("cache/rubigo/index.json").exists(), "{what}");
    }
}

/// Without a key of the user's own, only the key of Rubigo counts.
#[test]
fn the_built_in_key_is_the_default() {
    let out = Home::new().run(&server(INDEX, Some(SIG)), &["list"], &[]);
    assert!(
        !out.ok && out.text.contains("does not verify"),
        "{}",
        out.text
    );
}

const SKIP: &str = "RUBIGO_UNSIGNED_CATALOG";

#[test]
fn only_the_value_1_skips_the_check() {
    let url = server(INDEX, None);
    for value in ["", "0", "true", "11"] {
        let out = list(&Home::new(), &url, KEY_A, &[(SKIP, value)]);
        assert!(!out.ok, "{value:?} must not skip the check: {}", out.text);
    }
    let out = list(&Home::new(), &url, KEY_A, &[(SKIP, "1")]);
    assert!(out.ok, "{}", out.text);
    // Nor does the index have to match a signature that is there.
    let out = list(
        &Home::new(),
        &server(INDEX, Some(SIG)),
        KEY_B,
        &[(SKIP, "1")],
    );
    assert!(out.ok, "{}", out.text);
}

#[test]
fn skipping_the_check_once_does_not_last() {
    let home = Home::new();
    let url = server(INDEX, None);
    assert!(list(&home, &url, KEY_A, &[(SKIP, "1")]).ok);
    // The unsigned index is now in the cache: it must not serve, online or offline.
    for url in [url.as_str(), GONE] {
        let out = list(&home, url, KEY_A, &[]);
        assert!(!out.ok, "{url}: {}", out.text);
    }
}
