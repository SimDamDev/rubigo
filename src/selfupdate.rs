//! Update Rubigo itself, to the version named in the signed catalog.
//!
//! The catalog gives the exact file and its SHA-256, so the catalog signature covers the update.
//! Only a Windows copy installed with the setup program updates itself: elsewhere the user gets a
//! link to the release page.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow};

use crate::catalog::{Arch, Catalog, LauncherFile, LauncherRelease, Platform, SignatureStatus};
use crate::install::{self, Report};

/// The release of Rubigo in `catalog`, when it is later than this one.
pub fn available(catalog: &Catalog) -> Option<&LauncherRelease> {
    // Without a checked signature anyone on the network could name the file to run.
    if catalog.signature == Some(SignatureStatus::Skipped) {
        return None;
    }
    catalog
        .rubigo
        .as_ref()
        .filter(|r| install::newer(&r.version, env!("CARGO_PKG_VERSION")))
}

/// The setup program that updates this copy, when it can update itself.
pub fn setup_for(release: &LauncherRelease) -> Option<&LauncherFile> {
    let exe = std::env::current_exe().ok()?;
    setup_of(release, &exe, Platform::current()?, Arch::current()?)
}

fn setup_of<'a>(
    release: &'a LauncherRelease,
    exe: &Path,
    os: Platform,
    arch: Arch,
) -> Option<&'a LauncherFile> {
    if os != Platform::Windows || !installed_by_setup(exe) {
        return None;
    }
    file_for(release, os, arch)
}

fn file_for(release: &LauncherRelease, os: Platform, arch: Arch) -> Option<&LauncherFile> {
    release
        .files
        .iter()
        .find(|f| f.platform == os && f.arch == arch)
}

/// The setup program leaves its uninstaller next to the executable. The portable copy has none.
fn installed_by_setup(exe: &Path) -> bool {
    exe.parent()
        .is_some_and(|dir| dir.join("uninstall.exe").is_file())
}

/// Download the setup program into the directory `cache`, and check it.
pub fn fetch(cache: &Path, file: &LauncherFile, version: &str, report: Report) -> Result<PathBuf> {
    let dir = cache.join("downloads");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let dest = dir.join(setup_name(version));
    install::download_pinned(&file.url, &file.sha256, &dest, report)?;
    Ok(dest)
}

/// The version comes from the catalog: keep what is safe in a file name.
fn setup_name(version: &str) -> String {
    let version: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    format!("rubigo-{version}-setup.exe")
}

/// Start the setup program and leave: it cannot replace the executable while Rubigo runs.
/// /P shows only its progress, /R opens Rubigo again, /NS leaves the shortcuts as they are.
pub fn run_setup(setup: &Path) -> Result<()> {
    Command::new(setup)
        .args(["/P", "/R", "/NS"])
        .spawn()
        .map(drop)
        .map_err(|e| anyhow!("starting {}: {e}", setup.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(version: &str, signature: Option<SignatureStatus>) -> Catalog {
        let sha = "a".repeat(64);
        Catalog {
            schema_version: 1,
            generated: None,
            topics: vec![],
            apps: vec![],
            rubigo: Some(
                serde_json::from_str(&format!(
                    r#"{{"version":"{version}","page":"https://example.org/r","files":[
                        {{"platform":"windows","arch":"x86_64","url":"https://example.org/x.exe","sha256":"{sha}"}}]}}"#
                ))
                .unwrap(),
            ),
            signature,
        }
    }

    #[test]
    fn only_a_later_version_is_offered() {
        let ok = Some(SignatureStatus::Verified);
        assert!(available(&catalog("999.0.0", ok)).is_some());
        assert!(available(&catalog(env!("CARGO_PKG_VERSION"), ok)).is_none());
        assert!(available(&catalog("0.0.1", ok)).is_none());
        assert!(available(&catalog("nightly", ok)).is_none());
    }

    #[test]
    fn an_unsigned_catalog_never_updates_rubigo() {
        assert!(available(&catalog("999.0.0", Some(SignatureStatus::Skipped))).is_none());
    }

    #[test]
    fn the_file_matches_system_and_processor() {
        let cat = catalog("999.0.0", None);
        let rel = cat.rubigo.as_ref().unwrap();
        assert!(file_for(rel, Platform::Windows, Arch::X86_64).is_some());
        assert!(file_for(rel, Platform::Windows, Arch::Aarch64).is_none());
        assert!(file_for(rel, Platform::Linux, Arch::X86_64).is_none());
    }

    #[test]
    fn a_portable_copy_is_not_installed_by_setup() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("rubigo.exe");
        assert!(!installed_by_setup(&exe));
        std::fs::write(dir.path().join("uninstall.exe"), "").unwrap();
        assert!(installed_by_setup(&exe));
    }

    #[test]
    fn only_a_windows_copy_with_its_setup_updates_itself() {
        let mut cat = catalog("999.0.0", None);
        let rel = cat.rubigo.as_mut().unwrap();
        let mut linux = rel.files[0].clone();
        linux.platform = Platform::Linux;
        rel.files.push(linux);
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("rubigo.exe");
        let found = |os| setup_of(rel, &exe, os, Arch::X86_64).map(|f| f.platform);
        assert_eq!(found(Platform::Windows), None);
        std::fs::write(dir.path().join("uninstall.exe"), "").unwrap();
        assert_eq!(found(Platform::Windows), Some(Platform::Windows));
        assert_eq!(found(Platform::Linux), None);
    }

    #[test]
    fn the_name_of_the_setup_is_a_plain_file_name() {
        assert_eq!(setup_name("1.20.3"), "rubigo-1.20.3-setup.exe");
        assert_eq!(setup_name("1.0-rc1/..\\x:y"), "rubigo-1.0rc1..xy-setup.exe");
    }

    #[test]
    fn a_setup_that_cannot_be_checked_is_not_returned() {
        let mut cat = catalog("999.0.0", None);
        let mut file = cat.rubigo.as_mut().unwrap().files.remove(0);
        file.url = "http://127.0.0.1:1/x.exe".into();
        let cache = tempfile::tempdir().unwrap();
        let e = fetch(cache.path(), &file, "999.0.0", &|_| {}).unwrap_err();
        assert!(e.to_string().contains("not an https address"), "{e}");
        let downloads = cache.path().join("downloads");
        assert_eq!(std::fs::read_dir(downloads).unwrap().count(), 0);
    }

    #[test]
    fn a_setup_that_does_not_start_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(run_setup(&dir.path().join("setup.exe")).is_err());
    }

    /// The fake setup writes its arguments to a file next to it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_setup_is_started_without_its_wizard() {
        let dir = tempfile::tempdir().unwrap();
        let setup = dir.path().join("setup.exe");
        // Written by another process: a file still open for writing here cannot be started.
        let write = r#"printf '#!/bin/sh\necho "$*" > "$0.tmp" && mv "$0.tmp" "$0.args"\n' > "$1"
            chmod +x "$1""#;
        let written = Command::new("/bin/sh")
            .args(["-c", write, "sh"])
            .arg(&setup)
            .status();
        assert!(written.unwrap().success());
        run_setup(&setup).unwrap();
        // Rubigo leaves without waiting for it.
        let start = std::time::Instant::now();
        let args = loop {
            match std::fs::read_to_string(dir.path().join("setup.exe.args")) {
                Ok(args) => break args,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
            assert!(start.elapsed().as_secs() < 20, "the setup did not start");
        };
        assert_eq!(args, "/P /R /NS\n");
    }
}
