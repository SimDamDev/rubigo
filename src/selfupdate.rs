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
use crate::paths;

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
    if !cfg!(windows) || !installed_by_setup(&exe) {
        return None;
    }
    file_for(release, Platform::current()?, Arch::current()?)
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

/// Download and check the setup program.
pub fn fetch(file: &LauncherFile, version: &str, report: Report) -> Result<PathBuf> {
    let dir = paths::cache_dir().join("downloads");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // The version comes from the catalog: keep what is safe in a file name.
    let version: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    let dest = dir.join(format!("rubigo-{version}-setup.exe"));
    install::download_pinned(&file.url, &file.sha256, &dest, report)?;
    Ok(dest)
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
}
