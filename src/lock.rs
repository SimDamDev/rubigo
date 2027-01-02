//! One window of Rubigo at a time, and one installation at a time, whoever asked for it.
//!
//! The system holds these locks and frees them when the process ends, also after a crash: a file
//! left behind blocks nothing.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::install::{Event, Report};
use crate::paths;

/// Locks `file` until the answer is dropped. None when another Rubigo has it.
fn take(file: &Path) -> Result<Option<File>> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file)
        .with_context(|| format!("opening {}", file.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", file.display()))
        }
    }
}

/// Held by the Rubigo that installs, updates or removes an app.
pub fn installing(tries: u32, pause: Duration, report: Report) -> Result<File> {
    wait_for(
        &paths::data_dir().join("install.lock"),
        tries,
        pause,
        report,
    )
}

fn wait_for(file: &Path, tries: u32, pause: Duration, report: Report) -> Result<File> {
    for n in 0..tries {
        if let Some(lock) = take(file)? {
            return Ok(lock);
        }
        if n + 1 < tries {
            if n == 0 {
                report(Event::Log(
                    "Another Rubigo is installing an app; waiting for it to finish".into(),
                ));
            }
            std::thread::sleep(pause);
        }
    }
    bail!("another Rubigo is installing an app: try again once it is done")
}

/// Held by the Rubigo that has a window. None when there is one already.
pub fn window() -> Result<Option<File>> {
    take(&paths::data_dir().join("window.lock"))
}

/// Ask the Rubigo that has a window to show it, on the Updates page or where it is.
pub fn show_window(updates: bool) -> Result<()> {
    // Windows lets a program come to the front only when the one in front allows it.
    #[cfg(windows)]
    // SAFETY: a call without pointers.
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        AllowSetForegroundWindow(ASFW_ANY);
    }
    ask(&paths::data_dir().join("window.ask"), updates)
}

/// Was the window asked for since the last call? Then: on the Updates page?
pub fn window_asked() -> Option<bool> {
    asked(&paths::data_dir().join("window.ask"))
}

fn ask(file: &Path, updates: bool) -> Result<()> {
    std::fs::write(file, if updates { "updates" } else { "" })
        .with_context(|| format!("writing {}", file.display()))
}

fn asked(file: &Path) -> Option<bool> {
    let page = std::fs::read_to_string(file).ok()?;
    std::fs::remove_file(file).ok()?;
    Some(page == "updates")
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_lock_has_one_holder_and_a_file_left_behind_blocks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new").join("a.lock");
        let first = take(&file).unwrap();
        assert!(first.is_some());
        assert!(take(&file).unwrap().is_none());
        drop(first);
        assert!(file.exists());
        assert!(take(&file).unwrap().is_some());
    }

    #[test]
    fn a_lock_that_cannot_be_made_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(take(dir.path()).is_err());
    }

    #[test]
    fn the_wait_ends_with_the_other_installation_or_with_words() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.lock");
        let lines = Mutex::new(Vec::new());
        let report = |ev: Event| {
            if let Event::Log(line) = ev {
                lines.lock().unwrap().push(line);
            }
        };
        let other = Mutex::new(take(&file).unwrap());
        let e = wait_for(&file, 4, Duration::ZERO, &report).unwrap_err();
        assert!(e.to_string().contains("another Rubigo"), "{e}");
        // Said once, not at each try.
        assert_eq!(lines.lock().unwrap().len(), 1);
        // A single try does not announce a wait.
        assert!(wait_for(&file, 1, Duration::ZERO, &report).is_err());
        assert_eq!(lines.lock().unwrap().len(), 1);
        // The other one ends while this one waits.
        let free = |_: Event| drop(other.lock().unwrap().take());
        assert!(wait_for(&file, 3, Duration::ZERO, &free).is_ok());
    }

    #[test]
    fn the_window_is_asked_for_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("window.ask");
        assert_eq!(asked(&file), None);
        for updates in [true, false] {
            ask(&file, updates).unwrap();
            assert_eq!(asked(&file), Some(updates));
            assert_eq!(asked(&file), None);
        }
    }
}
