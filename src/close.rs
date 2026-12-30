//! Closing an app so that its files can be replaced (Windows only: elsewhere a running app does not
//! hold its files).

use std::path::Path;

use anyhow::Result;

/// The app runs from the directory to replace. Nothing has changed yet.
#[derive(Debug)]
pub struct InUse;

impl std::fmt::Display for InUse {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the app is open: close it, then try again")
    }
}

/// Is `exe` inside `dir`? Windows paths ignore case.
#[cfg_attr(not(windows), allow(dead_code))]
fn inside(exe: &str, dir: &str) -> bool {
    let (exe, dir) = (exe.to_lowercase(), dir.to_lowercase());
    exe.strip_prefix(dir.trim_end_matches('\\'))
        .is_some_and(|rest| rest.starts_with('\\'))
}

/// Asks the app in `dir` to close, as its own close button does. A part that has no window left is
/// then stopped. A window that stays open is never forced: it may be asking about unsaved work.
#[cfg(windows)]
pub fn close_app(dir: &Path) -> Result<()> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let dir = dir.display().to_string();
    for window in windows_of(&running(&dir)) {
        post_close(window);
    }
    loop {
        let pids = running(&dir);
        if pids.is_empty() {
            return Ok(());
        }
        let waited = start.elapsed();
        if waited > Duration::from_secs(3) && windows_of(&pids).is_empty() {
            pids.into_iter().for_each(stop);
        }
        if waited > Duration::from_secs(15) {
            anyhow::bail!("the app did not close: it may be waiting for your answer in its window");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Does this program run? `exe` is its full path.
#[cfg(windows)]
pub fn is_open(exe: &str) -> bool {
    let dir = Path::new(exe).parent().map(|d| d.display().to_string());
    dir.is_some_and(|dir| {
        running(&dir)
            .into_iter()
            .filter_map(program)
            .any(|p| p.to_lowercase() == exe.to_lowercase())
    })
}

#[cfg(not(windows))]
pub fn close_app(_dir: &Path) -> Result<()> {
    Ok(())
}

/// The processes whose program is in `dir`.
#[cfg(windows)]
fn running(dir: &str) -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut pids = Vec::new();
    // SAFETY: the snapshot is checked before use and closed once; `entry` has its size set.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            if program(entry.th32ProcessID).is_some_and(|exe| inside(&exe, dir)) {
                pids.push(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    pids
}

/// The full path of the program of a process.
#[cfg(windows)]
fn program(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: the handle is checked before use and closed once; `len` is the room in `path`.
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok
    };
    (ok != 0).then(|| String::from_utf16_lossy(&path[..len as usize]))
}

#[cfg(windows)]
fn stop(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: the handle is checked before use and closed once.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !process.is_null() {
            TerminateProcess(process, 0);
            CloseHandle(process);
        }
    }
}

/// The windows on screen of these processes, as numbers.
#[cfg(windows)]
fn windows_of(pids: &[u32]) -> Vec<isize> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows_sys::core::BOOL;
    struct Search<'a> {
        pids: &'a [u32],
        found: Vec<isize>,
    }
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the `Search` below, alive while EnumWindows runs.
        unsafe {
            let search = &mut *(search as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if IsWindowVisible(window) != 0 && search.pids.contains(&pid) {
                search.found.push(window as isize);
            }
        }
        1
    }
    let mut search = Search {
        pids,
        found: Vec::new(),
    };
    // SAFETY: `search` outlives the call.
    unsafe { EnumWindows(Some(look), &raw mut search as LPARAM) };
    search.found
}

#[cfg(windows)]
fn post_close(window: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    // SAFETY: a message without pointers; a window gone meanwhile is only an error.
    unsafe { PostMessageW(window as _, WM_CLOSE, 0, 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_inside_its_own_directory_only() {
        let dir = r"C:\Apps\frame";
        assert!(inside(r"c:\apps\Frame\frame.exe", dir));
        assert!(inside(r"C:\Apps\frame\bin\x.exe", r"C:\Apps\frame\"));
        assert!(!inside(r"C:\Apps\frame-rust\frame.exe", dir));
        assert!(!inside(r"C:\Windows\explorer.exe", dir));
    }

    #[cfg(windows)]
    #[test]
    fn stops_a_program_without_a_window_and_no_other() {
        use std::process::{Command, Stdio};
        let system = std::env::var("SystemRoot").unwrap();
        let ping = Path::new(&system).join(r"System32\PING.EXE");
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let start = |dir: &Path| {
            let exe = dir.join("ping.exe");
            std::fs::copy(&ping, &exe).unwrap();
            let mut cmd = Command::new(exe);
            crate::install::hide_console(&mut cmd);
            cmd.args(["-n", "60", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut mine, mut other) = (start(a.path()), start(b.path()));
        let exe = |dir: &Path| dir.join("PING.exe").display().to_string();
        assert!(is_open(&exe(a.path())));
        close_app(a.path()).unwrap();
        assert!(!is_open(&exe(a.path())));
        assert!(is_open(&exe(b.path())));
        assert!(mine.try_wait().unwrap().is_some());
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
    }
}
