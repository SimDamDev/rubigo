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
fn is_open(exe: &str) -> bool {
    // Windows also knows "C:\Program Files" as "C:\PROGRA~1": compare the real paths.
    let real = |path: &str| {
        let real = std::fs::canonicalize(path).ok();
        real.map_or(path.to_lowercase(), |p| p.to_string_lossy().to_lowercase())
    };
    let want = real(exe);
    let name = want.rsplit('\\').next().unwrap_or_default();
    processes()
        .into_iter()
        .filter(|(_, file)| file.to_lowercase() == name)
        .filter_map(|(pid, _)| program(pid))
        .any(|p| real(&p) == want)
}

#[cfg(not(windows))]
pub fn close_app(_dir: &Path) -> Result<()> {
    Ok(())
}

/// The processes whose program is in `dir`.
#[cfg(windows)]
fn running(dir: &str) -> Vec<u32> {
    processes()
        .into_iter()
        .map(|(pid, _)| pid)
        .filter(|pid| program(*pid).is_some_and(|exe| inside(&exe, dir)))
        .collect()
}

/// Every process, with the file name of its program.
#[cfg(windows)]
fn processes() -> Vec<(u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut all = Vec::new();
    // SAFETY: the snapshot is checked before use and closed once; `entry` has its size set.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return all;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            all.push((entry.th32ProcessID, text(&entry.szExeFile)));
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    all
}

/// A text of Windows, up to its zero.
#[cfg(windows)]
fn text(units: &[u16]) -> String {
    let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Is the app open? `run` is the command that opens it. Gives what to tell the user; an error when
/// nobody can know.
#[cfg(windows)]
pub fn open_now(run: &[String]) -> Result<Option<String>> {
    let exe = match run {
        [_, link] if link.to_lowercase().ends_with(".lnk") => target(link),
        [exe, ..] => Some(exe.clone()),
        [] => None,
    };
    let Some(exe) = exe else {
        anyhow::bail!("Windows does not say which program this app is");
    };
    if is_open(&exe) {
        return Ok(Some("the app is open".into()));
    }
    let copies: Vec<(u32, String)> = processes()
        .into_iter()
        .filter(|(_, name)| copy_of(name, &exe))
        .collect();
    // Without a window it may be a service, that always runs.
    let shown = |pid: u32| !windows_of(&[pid]).is_empty();
    let copy = copies.into_iter().find(|(pid, _)| shown(*pid));
    Ok(copy.map(|(_, name)| format!("{name} is open and may be this app")))
}

/// Does the program `name` have the name of the program `exe`, or that name and more? Argus runs
/// with more rights as "argus-admin.exe", from another directory.
#[cfg(any(windows, test))]
fn copy_of(name: &str, exe: &str) -> bool {
    let stem = |path: &str| {
        let file = path.rsplit('\\').next().unwrap_or_default().to_lowercase();
        file.strip_suffix(".exe").map(str::to_owned)
    };
    let (Some(name), Some(app)) = (stem(name), stem(exe)) else {
        return false;
    };
    !app.is_empty()
        && name
            .strip_prefix(&app)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_', ' ']))
}

/// The program behind a shortcut.
#[cfg(windows)]
fn target(link: &str) -> Option<String> {
    let exe = package_target(link).or_else(|| file_target(link))?;
    exe.to_lowercase().ends_with(".exe").then_some(exe)
}

/// The shortcut of a Windows package names no file, only a part of the package: Windows Installer
/// knows where that part is.
#[cfg(windows)]
fn package_target(link: &str) -> Option<String> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
        INSTALLSTATE_LOCAL, MsiGetComponentPathW, MsiGetShortcutTargetW,
    };
    let link: Vec<u16> = link.encode_utf16().chain([0]).collect();
    let (mut product, mut feature, mut component) = ([0u16; 39], [0u16; 39], [0u16; 39]);
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: each text has the 39 units that Windows asks for, `len` is the room in `path`, and
    // the link ends with a zero.
    let state = unsafe {
        let found = MsiGetShortcutTargetW(
            link.as_ptr(),
            product.as_mut_ptr(),
            feature.as_mut_ptr(),
            component.as_mut_ptr(),
        );
        if found != 0 {
            return None;
        }
        MsiGetComponentPathW(
            product.as_ptr(),
            component.as_ptr(),
            path.as_mut_ptr(),
            &mut len,
        )
    };
    (state == INSTALLSTATE_LOCAL).then(|| text(&path))
}

/// The file that an ordinary shortcut opens.
#[cfg(windows)]
fn file_target(link: &str) -> Option<String> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};
    let read = || -> windows::core::Result<String> {
        let mut path = [0u16; 1024];
        // SAFETY: `path` outlives the calls. No find data is asked for.
        unsafe {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let file: IPersistFile = shell.cast()?;
            file.Load(&HSTRING::from(link), STGM_READ)?;
            shell.GetPath(&mut path, std::ptr::null_mut(), 0)?;
        }
        Ok(text(&path))
    };
    // SAFETY: each start that worked has its end, after the last use of what it gave.
    unsafe {
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let path = read().ok();
        if started.is_ok() {
            CoUninitialize();
        }
        path
    }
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

    #[test]
    fn a_copy_has_the_name_of_the_app() {
        let argus = r"C:\Program Files\Argus\argus.exe";
        for name in ["argus.exe", "Argus-Admin.EXE", "argus_x.exe", "argus 2.exe"] {
            assert!(copy_of(name, argus), "{name}");
        }
        for name in ["argus", "arguseyes.exe", "my-argus.exe", "explorer.exe", ""] {
            assert!(!copy_of(name, argus), "{name}");
        }
        assert!(!copy_of("x.exe", "") && !copy_of("-x.exe", r"C:\a\.exe"));
    }

    #[cfg(windows)]
    #[test]
    fn nobody_knows_about_an_app_without_a_program() {
        let run = |run: &[&str]| open_now(&run.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(run(&[]).is_err());
        assert!(run(&["explorer.exe", r"C:\no such\link.lnk"]).is_err());
        let exe = r"C:\no such\program of nobody.exe";
        assert_eq!(run(&[exe]).unwrap(), None);
        // Something else than a shortcut after the program is only an argument.
        assert_eq!(run(&[exe, "--quiet"]).unwrap(), None);
    }

    #[cfg(windows)]
    #[test]
    fn stops_a_program_without_a_window_and_no_other() {
        use std::process::{Command, Stdio};
        let system = std::env::var("SystemRoot").unwrap();
        let ping = Path::new(&system).join(r"System32\PING.EXE");
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let start = |dir: &Path, name: &str| {
            let exe = dir.join(name);
            std::fs::copy(&ping, &exe).unwrap();
            let mut cmd = Command::new(exe);
            crate::install::hide_console(&mut cmd);
            cmd.args(["-n", "60", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut mine, mut other) = (start(a.path(), "ping.exe"), start(b.path(), "ping.exe"));
        let exe = |dir: &Path| dir.join("PING.exe").display().to_string();
        assert!(is_open(&exe(a.path())));
        // The same file, written in another way.
        let name = a.path().file_name().unwrap();
        assert!(is_open(&exe(&a.path().join("..").join(name))));
        close_app(a.path()).unwrap();
        assert!(!is_open(&exe(a.path())));
        assert!(is_open(&exe(b.path())));
        assert!(mine.try_wait().unwrap().is_some());
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        // A copy of the app that has no window may be a service: it does not count as open.
        let mut service = start(b.path(), "rubigo-test-service.exe");
        let open = open_now(&[r"C:\no such\rubigo-test.exe".into()]);
        service.kill().unwrap();
        service.wait().unwrap();
        assert_eq!(open.unwrap(), None);
    }
}
