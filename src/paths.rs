use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn dirs() -> &'static directories::ProjectDirs {
    static DIRS: OnceLock<directories::ProjectDirs> = OnceLock::new();
    DIRS.get_or_init(|| {
        directories::ProjectDirs::from("ch", "simdam", "simdam-launcher")
            .expect("no home directory")
    })
}

/// Apps installed by the launcher itself ("download" installers) and `installed.json`.
pub fn data_dir() -> &'static Path {
    dirs().data_dir()
}

pub fn cache_dir() -> &'static Path {
    dirs().cache_dir()
}

/// Directory of an app installed by the launcher. The id comes from the catalog, so it is
/// checked first: only ids that match the catalog schema can become a directory name.
pub fn app_dir(id: &str) -> anyhow::Result<PathBuf> {
    if !is_valid_app_id(id) {
        anyhow::bail!("invalid app id {id:?}: expected reverse-DNS like org.example.App");
    }
    Ok(data_dir().join("apps").join(id))
}

/// `^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)+$`, the `id` pattern of the catalog schema.
fn is_valid_app_id(id: &str) -> bool {
    let mut labels = 0;
    for label in id.split('.') {
        let ok = !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !ok {
            return false;
        }
        labels += 1;
    }
    labels >= 2
}

/// Locate an executable on PATH.
pub fn which(cmd: &str) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or(".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|s| s.to_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        exts.iter()
            .map(|ext| dir.join(format!("{cmd}{ext}")))
            .find(|p| p.is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Rule from the catalog schema: ^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)+$
    #[test]
    fn app_dir_accepts_reverse_dns_ids() {
        for id in [
            "org.qgis.qgis",
            "com.getartcraft.GridCraft",
            "io.github.a-b_c.x9",
        ] {
            let dir = app_dir(id).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(dir, data_dir().join("apps").join(id));
        }
    }

    #[test]
    fn app_dir_refuses_ids_outside_the_schema() {
        for id in [
            "",
            "qgis",
            "..",
            "../org.evil",
            "org.qgis/../..",
            "org..qgis",
            ".org.qgis",
            "org.qgis.",
            "org.qgis\\..",
            "C:\\org.evil",
            "/etc/org.evil",
            "org.qg is",
            "org.qgis\n",
            "org.qgïs",
        ] {
            assert!(app_dir(id).is_err(), "{id:?} must be refused");
        }
    }
}
